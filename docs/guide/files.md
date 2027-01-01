# Working with files

Everything about files and folders in detail: marking, copying, deleting,
opening, properties and comments. For a first tour see
[Getting started](getting-started.md).

- [Folders and paths](#folders-and-paths)
- [Removable drives](#removable-drives)
- [Folders you may not read: administrator mode](#folders-you-may-not-read-administrator-mode)
- [Selecting and marking files](#selecting-and-marking-files)
- [Views in detail](#views-in-detail)
- [Copying and moving](#copying-and-moving)
- [If something goes wrong](#if-something-goes-wrong)
- [When a file already exists](#when-a-file-already-exists)
- [When copying does not work](#when-copying-does-not-work)
- [Symbolic links](#symbolic-links)
- [Permissions and times](#permissions-and-times)
- [Clipboard and drag and drop](#clipboard-and-drag-and-drop)
- [Deleting and the trash](#deleting-and-the-trash)
- [Undo](#undo)
- [Creating and editing files](#creating-and-editing-files)
- [Creating links](#creating-links)
- [Names and file lists](#names-and-file-lists)
- [Opening files and running programs](#opening-files-and-running-programs)
- [Properties](#properties)
- [File comments](#file-comments)
- [Windows and the saved session](#windows-and-the-saved-session)

## Folders and paths

**The path bar.** Click a panel's path to select it, to copy or replace it.
**Ctrl+L** puts the cursor in the path of the active panel.

- While you type, lcmd suggests folders that start with your text (case does not
  matter). A trailing `/` (or `~/`) lists every subfolder, at most 200; hidden
  ones when the panel shows them or your text starts with `.`.
- **Up** and **Down** choose a suggestion, **Enter** opens it, **Esc** discards
  your changes.
- A folder that does not exist, or a path with nothing to open, highlights the
  field and a tooltip says why.
- The path of a file opens its folder with the cursor on the file.
- A path in quotes, as Windows Explorer's "Copy as path" and shells write it, is
  taken without the quotes, unless something really has that name.
- You can type a place inside an archive as lcmd shows it
  (`/path/a.zip!folder`), and `trash:///` for the trash (the Recycle Bin on
  Windows).
- The address of a server that is already mounted opens at once. While a share
  does not answer, a line under the path says that lcmd waits; **Esc** stops
  waiting.

**History.** Back and Forward show each folder as you left it, with the same
cursor and scroll position. When you go up, or enter a folder in another way,
this is restored only for the folder that the panel left last (and, going up
level by level, for the folders it came down through). Other folders open at the
first row.

**Changes from outside.** Panels follow changes in local folders. On network and
9p mounts, where the system does not report changes reliably, lcmd checks them
again at intervals.

**Places.** The folder button, **Alt+F1** (left panel), **Alt+F2** (right panel)
and **Ctrl+D** (active panel) open Places: your folders, GTK bookmarks, mounted
volumes, drives that are not mounted, the Trash and, where available, saved
network locations, network resources and Connect to server.

Your folders are Home and, below it, Desktop, Documents, Downloads, Music,
Pictures, Public, Templates and Videos, as your system has them set up: under
their own names on Linux, with translated names on Windows. One that does not
exist or is the home folder itself is not listed, nor is one you have
bookmarked, which is in the bookmarks. In Flatpak only what the sandbox may see
is listed.

**Saved network locations.** Network > Manage network locations… keeps a list of
servers. See [Saved locations](network.md#saved-locations).

## Removable drives

Under "Devices", Places also lists volumes that are not mounted yet (USB sticks,
SD cards, discs, encrypted volumes) as "Not mounted". They appear even in a menu
that is already open when you plug the drive in.

- **Enter** mounts a drive and shows it in the panel. The system may ask for a
  passphrase or for authorisation.
- Preferences > General > "Mount removable drives when inserted"
  (`general.automount_removable`, off by default) mounts a drive once each time
  you plug it in, for desktops that do not do it themselves.
- A mounted drive has Unmount and Eject buttons in Places (**Ctrl+U** and
  **Ctrl+E** on the focused row). System mounts such as `/` or `/boot` have none.
- Files > Unmount drive and Eject drive (also in the command palette; no default
  keys) act on the drive that the active panel shows.
- Before a drive is unmounted, lcmd moves its panels and an idle terminal off it.
  After an eject it says "Safe to remove".
- A panel whose drive or share goes away (unmounted elsewhere or unplugged)
  moves to the nearest folder that still exists, with a notice.
- On Windows you can eject removable drives from Places. A PowerShell or cmd
  terminal that waits at its prompt in that drive leaves it first. Another shell,
  or one that runs a program, stays, and lcmd reports the drive as in use.

**When a drive is busy** (a terminal is inside it, for example), Unmount and
Eject ask what to do and name the programs. Programs of other users, and all
programs in the Flatpak, are named by process number only. **Cancel** (the
default) leaves the drive mounted; the other button unmounts or ejects it by
force, as far as the system offers that. The dialog updates the list and closes
by itself when the drive is free.

## Folders you may not read: administrator mode

A folder, archive or disk image that you may not read shows **Permission
denied** in its panel. For a plain file that you may not read, **Enter** shows a
notice with its name and a button that opens its folder as administrator.

**Linux.** Choose **Open as administrator**: on that page, in the notice, in the
context menu of folders (under **More**), archives and disk images (under
**Open with**), or as a command (Commands menu, command palette; no default
key). The system asks for your password
(polkit; lcmd never sees it). The mode then applies to the **whole window**:
every local file access of both panels, all tabs and all jobs has administrator
rights. The interface itself does not run as root.

- A banner says "This window works with administrator rights" and has the button
  **Leave administrator mode** (also the command Open without administrator
  rights). Both panels reload when the mode starts and ends.
- The mode is never saved. After a restart you have normal rights.
- The path bar opens and completes what the administrator may read.
- Copies are as fast as normal ones (instant on Btrfs and XFS).
- Not available in this mode: the trash (delete permanently instead), Edit (F4),
  Test and Update of archives, and RAR and 7z archives (they need external
  tools). Archives and disk images are read-only.
- Panels do not follow outside changes; use **Ctrl+R**.
- A symbolic link that another user controls (their own, or in their folder)
  opens only what belongs to that user, so that nobody can lead the administrator
  somewhere else. To go further, open the real location. A job reports such an
  item and reads, writes and changes nothing there.
- Opening a file with an application, and the terminal, still run as you.
- If you cancel the password question, or authentication or the start of the
  helper fails, a notice says so and nothing changes. If the helper stops, the
  window returns to normal rights.

The `.deb`, the binary tarball and the Arch package install the needed helper
(`/usr/libexec/lcmd-helper`) and its polkit policy. For the tarball, run its
`install.sh --prefix /usr` as root to get the policy.

**Flatpak, AppImage, or no helper or `pkexec`.** Where the desktop offers it
(GVfs "admin" backend), only the one location is opened again as administrator,
as `admin:///<path>`, like "Open as Administrator" in GNOME Files. A key badge
before the path returns that panel to normal rights. You can also type such a
path. Archives and disk images opened this way are read-only.

**Windows.** Run lcmd itself as administrator. It then always shows the banner,
as it does when you run lcmd as root on Linux.

**Who owns the copies.** What administrator mode writes would belong to root. If
the files belong to somebody else than the folder they go to, lcmd asks once,
before writing anything, "Who should own the copies?":

- **Folder's owner**: the user and group of the target folder.
- **Original owner**: each copy belongs to whom its source belongs to.
- **Cancel** copies nothing.

The answer holds for the whole operation. It applies to Copy, Unpack and
Synchronize folders; a move keeps the owner without asking. To always do the
same, tick "Always use this answer and don't ask again" before you answer, or
set Preferences > File operations > "Owner of files copied in administrator
mode", which also brings the question back ("Ask").

- For Unpack, the original owner is the one that the archive or disk image
  records (TAR, Unix file systems): by name where this system knows it, else by
  number. Formats that record no owner (ZIP, 7z, most servers) give root.
- Folders that were already there never change.
- A file system without owners (FAT, exFAT) is not asked about. One that refuses
  owners (an NFS share that maps root to nobody) is reported once; the copies are
  still there.
- A program keeps the set-user-ID bit only if its owner stays the same. It keeps
  the set-group-ID bit only if its group stays the same and belongs to root.

## Selecting and marking files

Commands work on the marked files, or on the file under the cursor when nothing
is marked. The basic keys are in [Marking files](getting-started.md#marking-files).

- **Space** and **Insert** toggle a mark and move down. Preferences > Panels and
  layout can make Space only show the size of a folder ("Space key"), or stay on
  the item ("Space moves to the next item").
- **Shift+Up** and **Shift+Down** toggle the mark of each row you leave. On the
  first or last row they toggle its mark and the cursor stays.
- **Shift+Home**, **Shift+End**, **Shift+Page Up** and **Shift+Page Down** give
  all rows to there the opposite of the mark of the item under the cursor.
- In Brief and Thumbnails the arrows move to the neighbour in the grid and stop
  at its edges; with **Shift** (also Left and Right) they mark.
- **Ctrl+click** toggles a mark and **Shift+click** marks the range from the
  cursor, in all views.
- **Ctrl+A** selects the visible entries, **Ctrl+Shift+A** clears marks,
  **Keypad \*** inverts the visible marks.

**Marking by pattern.** **Keypad +** marks and **Keypad -** unmarks. The dialog
says live how many entries match.

| Pattern | Marks |
|---|---|
| `*.jpg` | all names ending in `.jpg` (case does not matter unless you tick "Case sensitive") |
| `*.jpg;*.png` | several masks, separated by `;` |
| `report?.txt` | `report1.txt`, `reportA.txt`, but not `report10.txt` |
| `*.log;\|debug*` | all `.log` files except those starting with `debug` (a leading `\|` excludes; type the bar without the backslash) |
| `IMG_[0-9]*` | names starting with `IMG_` and a digit |

- Choose **Regex** for a regular expression such as `^IMG_\d{4}\.jpg$`.
- "More conditions" also selects by size, modification date (a range or the last
  N days) and attributes: hidden, read-only, executable, symbolic link, file or
  folder.
- Used patterns are remembered (press Down in the entry). You can save one under
  a name ("Saved").

**Ctrl+F** uses the same dialog to filter the panel. An empty mask clears the
filter.

## Views in detail

The views and their keys are listed in [Views](getting-started.md#views). Your
own views and columns are in
[Views and columns](customization.md#views-and-columns).

- **Sorting.** Click a column header, or use **Ctrl+F3** to **F6**. Names are
  ordered by the rules of your system's language, without regard to case, and
  numbers by their value; see [Order of names](customization.md#order-of-names).
  Sizes use the decimal separator of your locale.
- Sort order and view are remembered for each tab. Column widths you set are
  remembered for each column view.
- **Hidden files** (names that start with a dot; on Windows the files with the
  hidden attribute) are not shown at first. **Ctrl+H** shows and hides them in
  the active panel, and Preferences > Appearance > "Show hidden files" keeps
  them shown. Settings from an earlier use of lcmd that do not say either way
  keep them shown. A folder with nothing but hidden files says so, with their
  number and the key that shows them. Shown, they are drawn dimmed, except
  where a mark or a colour rule gives the name a colour. On Windows the Attr
  column marks read-only, hidden and system files with R, H and S.
- **Thumbnails.** **Ctrl+plus** (or **Ctrl+=**) and **Ctrl+minus** change the
  size, **Ctrl+/** restores it: 48, 64, 96, 128, 160, 192, 256, 384 or 512
  pixels. Preferences > Appearance > Thumbnail size sets it too. Sizes above 128
  use the large (256) and x-large (512) thumbnails of the desktop's shared
  thumbnail cache.
- **Miller columns** show the parent folder on the left (click an item to go
  there), the file list in the middle and a preview on the right: the first 200
  items of a folder, or the size, date and type of a file. Marks, filters,
  sorting and operations work on the middle list. The root and search results
  have no parent column.
- **Left** and **Right.** **Left** goes to the parent folder, with the cursor on
  the folder you came from, and **Right** enters a folder. In Brief and
  Thumbnails they move in the grid instead; **Backspace** goes to the parent in
  every view. In Full view **Right** also opens an archive or disk image, even
  when Enter does not, or an [e-mail message](archives.md#e-mail-messages), and
  **Left** leaves it.
- **Ctrl+Shift+F1** opens your first custom view and, while one is shown, the
  next one.

**Owner column.** It shows who owns a file or folder. Add it to a view with
**Add column…** in Preferences > Panels and layout > View modes. It shows the name
that the archive or remote place gives, or else, for local files, the account
name (with network accounts it can appear a moment later). A user number from an
archive, disk image or server belongs to another system, so it is shown as a
number. The cell is empty where there is no owner, such as on FAT drives, and for
local files on Windows. Sorting is by name, then by number; entries without an
owner stay together.

## Copying and moving

**F5** copies and **F6** moves the marked items to the other panel's folder.
The dialog has:

| Field | Meaning |
|---|---|
| Destination | A folder, filled in with the other panel's folder; a mask at the end renames ([below](#renaming-with-a-mask)) |
| What to do when a file exists | Ask, Skip, Overwrite, Overwrite if newer, if smaller or if larger, Skip if same size and date, Auto rename |
| Only files matching | Copy only files that match a mask, for example `*.txt` |
| Preserve permissions & times | See [Permissions and times](#permissions-and-times) |
| Verify after copy | Check the copy against the source |
| Copy what symbolic links point to | See [Symbolic links](#symbolic-links) |

**Without the dialog.** Tick **Always copy to the other panel and don't ask
again** (or the same for moving) and confirm the dialog. From then on **F5** (or
**F6**) starts at once, into the other panel's folder, with the settings'
choices for verifying, symbolic links and existing files; permissions and times
are kept. The end message has **Undo** as before, and existing files are asked
about as before. Copy and Move are set separately, and Preferences > File
operations > **Confirm before copying** and **Confirm before moving** bring the
dialogs back. The dialog still opens when both panels show the same folder, when
the other panel is not on screen (one panel only, or quick view), when the items
are inside an archive or disk image or go into one, and when the other folder is
gone or does not answer. For one time only, choose **Copy with options…** or
**Move with options…** in the Files menu or the command palette; you can give
them shortcuts in Preferences > Keyboard. Drag and drop and paste are not
affected.

**Queue** (**F2**) starts the job without the progress window; see
[The job queue](getting-started.md#the-job-queue). To rename one file, use
**F2** in the panel. While you type a name (F2, F7, a new file), lcmd says at
once why it cannot be used, for example a `:` on a FAT drive, or a name that
exists.

**Names the destination cannot hold.** If a copy, move, unpack or restore meets
such a name, lcmd asks you to **Rename** it (it proposes a name that works) or
**Skip** it. "Do this for all names that are refused" handles the rest the same
way. A new name is always a free one, so nothing is overwritten. The final
message says how many names were changed.

**Copy here.** **Shift+F5** copies the marked items into the same folder under a
new name: a name for one item, a mask such as `*_copy.*` for several. It does
not work inside archives.

### Renaming with a mask

If the last part of the destination contains `*` or `?`, the items are renamed:
`/backup/*.bak` copies `a.txt` to `/backup/a.bak`. It works for Copy, Move and,
for several items, Copy here.

The mask is split at its first dot that is not its first character. Before the
dot is the name part, after it the extension part, which may itself contain
dots. In the name part, `*` is the old name without its extension; in the
extension part, `*` is the old extension. `?` is the character at the same
position of that part. A mask without such a dot keeps the extension. For
`a.txt`:

| Mask | Result | Use |
|---|---|---|
| `*.bak` | `a.bak` | change the extension |
| `*.` | `a` | drop the extension |
| `old_*` / `*_old` | `old_a.txt` / `a_old.txt` | prefix or suffix the name |
| `*.*_old` | `a.txt_old` | suffix the extension |
| `*.*.orig` | `a.txt.orig` | add an extension |
| `.*` | `.a.txt` | hidden copy (the dot is not doubled for `.bashrc`) |
| `*` or `*.*` | `a.txt` | keep every name |

The folder must exist. A folder that is copied gets the new name; the files
inside keep theirs.

## If something goes wrong

A copy is written under a partial name, `name.ext.lcmd-part-…`, and gets its
own name only when it is complete; a file that it replaces stays until then. A
failure or Cancel removes the partial file, or lcmd names it. If lcmd is killed
or the computer is switched off, a partial file can stay behind. lcmd remembers
what it was writing and [removes it at the next start](#unfinished-files-of-an-earlier-run).

While lcmd runs, its panels do not list its own partial files and folders.
Those of an lcmd that was ended are listed like any file (on Linux, hidden
files must be shown for names that start with a dot).

### Unfinished files of an earlier run

When lcmd ended in the middle of its work, the next start removes the partial
files it left and says so: "lcmd ended while files were being copied. 1
unfinished file was removed from …". **Details** lists them with their folders.

- Only a file that is certainly lcmd's own is removed: it has the partial name
  and is the very file that was being written. Anything else stays and is named.
- An old file that lcmd had renamed out of the way for a moment is never
  removed. It gets its name back, or lcmd says where it is if that name is taken.
- A file on a disk that is not connected waits until the disk is back, for at
  most 30 days.
- A file on a server is only named; delete it there. The same goes for some
  files on FAT and exFAT drives after they were unplugged.
- A file that had existed for less than about half a second can stay behind
  unnoticed. Its name ends in `.lcmd-part-…` and digits; you can delete it.

A file that replaces another is written to the disk before it takes the name,
so that a power cut or a pulled stick leaves the old or the new one (ext3 and
ext4 see to this by themselves). On a file system without a journal, as on most
USB sticks and memory cards, lcmd also has it written out at the end of the
job, on Linux. The job shows that it is finishing meanwhile; on a slow drive
this takes a while. New files that replace nothing are not held back: wait for
the drive to be ejected before you pull it.

A move to another file system removes a source only when the copy is on the
disk, so that a power cut cannot lose both. On Windows this covers what is in the
files; their names and folders are written by the system soon after. On a slow
drive the job shows that it is finishing while the data is written. A source that changes or
gets new files while it is moved is kept and reported, and so is one whose copy
another program has removed or moved away meanwhile. Sources on servers and in
the cloud are looked at again in the same way; a change shows by the size and
the time, as far as the server tells them. All this holds in administrator mode
too.

**Cancel** also works while a job is finishing on a slow drive. A move then
keeps the sources it has not removed yet, and removes the copies that are not
known to be on the disk. A copy that it cannot remove is named. The message says
how many items had been moved already.

## When a file already exists

If you chose **Ask**, the question shows the size and time of both files (for
folders only the time). **Abort** stops the job. **Skip** leaves the file as it
is; it is the default, so Enter never replaces anything. The third button does
what the drop-down **Action** says and is named after it:

| Action | What happens |
|---|---|
| **Overwrite** (preselected); **Merge and overwrite** for a folder onto a folder | Replaces the file, or merges the folders |
| **Overwrite if newer**, **if smaller**, **if larger** | Replaces only if the source is newer, or the destination is smaller or larger than the source; else skips. A file with an unknown time does not count as newer |
| **Skip if same size and date** | Leaves out a file that has the size and the modification time of the one there, and asks about one that differs ([below](#skipping-files-that-are-the-same)) |
| **Resume** | Appends the missing part ([below](#resume)) |
| **Rename** | Gives the new file another name (typed in the field, else `name (1).ext`) |
| **Rename existing** | Renames the file that is there (typed name, else `name (2).ext`) and writes the new one under the original name |

The name field is active only for the two Rename actions. Undo puts both files
back.

The message at the end then says what was done and what you left out, such as
"Copied items · 1 skipped". A job is only called incomplete when something could
not be done.

**Folders.** For "if newer", "if smaller" and "if larger", two folders are
merged and the rule decides for each file that is on both sides, at every depth.
New files are copied; kept files are reported as skipped. Inside, a file never
replaces a folder or the reverse, and a link, or anything onto a link, stays as
it is (a link to a folder at the destination is merged into). After a move, the
kept files and their folders stay in the source.

### Skipping files that are the same

**Skip if same size and date** compares the size and the
modification time, never the contents: two files can pass as the same and hold
something else. Times count as equal when they differ by no more than the
coarser of the two places can store (2 seconds on FAT and in ZIP files, a
second or more on servers). A file whose size or time is not known is not the
same, and a link is not either.

A file that is the same is skipped; a move leaves it where it is, and the message
at the end counts it. A file that differs is asked about, without this choice.
With **Apply to all**, identical files are skipped for the rest of the job and
you are still asked about those that differ, until you give one of them an
answer with **Apply to all** too. Folders are merged, and this holds for every
file inside.

**Name already taken.** Some items cannot be replaced: a file onto a folder, a
folder onto a file, or an item onto itself (copy into its own folder). Then lcmd
asks with **Abort**, **Skip** and **Rename** (and **Rename existing**, except for
an item onto itself). This happens inside a merged folder too, and also when you
chose Overwrite in advance or for all. The "newer", "smaller" and "larger" rules
just skip such items.

**Apply to all** gives the same answer for the rest of the job (for "Name
already taken": for every later item with the same cause). Archives unpacked
together count as one job. The Copy dialog and Preferences > File operations >
"When files conflict" can choose the answer in advance: Skip, Overwrite (also only
if newer, smaller or larger), Skip if same size and date (which
still asks about the files that differ) or Auto rename.

**A file that appears during the job.** When another program makes a file or folder
under a name that was free at the start, it is not replaced either: the same
question comes, or the answer you gave for all.

**The source is safe.** If the destination turns out to be the source reached
another way (a link leading back into it, a hard link, a bind mount), the item
is left alone and reported, and a move keeps it. On servers and inside archives
only the same address can be recognised.

### Resume

**Resume** is offered when the destination file is smaller than the source, as
after a copy that stopped part-way; then it is preselected. The bytes that are
there are kept, the rest is copied after them, and the times are set as usual.
First lcmd compares the last block of the destination with the same part of the
source. If they differ, it says that the file is not a partial copy of this
source and offers **Overwrite**. With "Verify after copy" on, the whole file is
checked. Resume works for local files and network places that can append. It
does not work for archives, disk images, cloud storage, or a source inside an
archive.

## When copying does not work

**An item cannot be read.** A file or folder inside a copied or moved folder that
cannot be read (no permission, damaged, removed meanwhile) is asked about on its
own: **Retry**, **Skip** (leaves out only that item) or **Abort**. "Apply to all"
covers later ones. The job ends as partly done, and a move keeps the source
folder. Problems of the destination (full, read-only) and a lost connection are
asked about once for the whole folder. Packing asks the same way about what it
cannot open, and writes the archive without what you skip.

**The destination folder is gone.** When a local destination folder is removed, unmounted or
replaced by another one or by a link during a job, nothing more is written there
and no new folder is made in its place. After **Skip** the job ends; a move keeps
what it had not moved yet. **Retry** goes on once the folder is back.

Common failures (no space, connection lost, no answer, a drive that was pulled
out or is damaged) are said in one sentence, in the question and in the message
at the end; the system's own text is under **Details**.

**Another program holds the file.** When copying, moving or deleting fails for
this reason, the question names the program: "It is in use by Word (process
4242)." With several programs it names up to three, then "and N more". **Retry**
looks again. lcmd does not close programs for you.

- **Windows:** this covers a file that is locked or denied and a folder that
  cannot be removed. For a folder, the files under it are checked (up to 1000
  files or 200 ms). A program that only has the folder as its current folder is
  not found.
- **Linux:** this covers "busy" errors (writing a running program, removing a
  mount point) and finds programs of your own user that have the item open, as
  their working folder, program or mapped file.

**Not enough space.** When a copy, or a move between file systems, starts (after
jobs queued before it), lcmd compares the size of the files (with "Only files
matching", of the matching ones) with the free space. If there is less room, it
asks "Not enough free space on …: … needed, … free" with **Copy anyway**
(**Move anyway**) and **Cancel**. The figure is approximate. Nothing is asked
when the free space is unknown (many network places, cloud storage) or when a
move stays on one file system.

**Files of 4 GiB or more on FAT.** FAT cannot hold them (exFAT can). lcmd names
them before copying anything: **Skip those files** copies the rest (the skipped
ones are listed as not copied, and a move leaves them), **Cancel** stops the job.

## Symbolic links

A copy normally keeps a symbolic link as a link with the same target (relative
stays relative), even if the target does not exist. A move within one file system
just renames the link.

**Copy what symbolic links point to** (check box in the Copy and Move dialogs)
copies the target instead; a link to a folder becomes a real folder. Its default
is Preferences > File operations (off), which also applies to drag and drop and
paste. Changing the box affects only that operation.

With this option on:

- A link that leads to a folder above itself (a loop) is skipped and reported.
  A link whose target does not exist is reported like a read error (skip or
  retry).
- With "Only files matching", a link to a folder is treated as a folder: only
  matching files in it are copied, whatever the link is called.
- A move never changes what the link points to. It removes the link only when all
  of it was copied (every file matched and was transferred, and no folder in it
  was empty).

**Where links cannot be stored** (network places, cloud storage, archives, FAT
and exFAT drives), lcmd asks once per operation, with "Apply to all": **Copy
target** copies what the link points to; **Skip** leaves the link out (it is
listed in the result, and a move keeps the source link).

**Windows without Developer Mode** does not allow symbolic links. A link to a
folder on a local drive becomes a junction. Other links cannot be made, by
"Create link", copy, move to another drive or unpack. lcmd says so, and where to
turn Developer Mode on (search for "Developer Mode" in Windows Settings), once
for all the links of a job.

## Permissions and times

**Preserve permissions & times** keeps the permissions (on Windows the
attributes) and the modification times of the files and of the folders the job
creates. A folder that was already there keeps its own.

- A new folder gets them when everything is in it. Until then, also if you
  cancel, nobody can open it who cannot open the source folder.
- A destination that cannot store them (FAT, many network places) goes without.
  One that refuses the permissions of a folder is reported; the folder and its
  contents stay, and a move keeps the source.
- SFTP keeps file permissions too. Over SFTP and FTP, a file that is closed to
  others is closed to them on the server from the first byte, where the server
  sets permissions. A server that refuses them still gets the file. A server that
  sets only the times of files leaves folder times as they are.
- When a read-only folder is moved to another file system, it is copied but its
  contents cannot be removed from the source.
- **F5 out of an archive** sets the times, never the archive's permissions.
  **Unpack** always sets the permissions (reduced by your umask) and times from
  the archive, and a private folder is never open to others, even while it is
  filled or after a cancel.
- **Restore** from the trash keeps permissions and times, also when it moves the
  item to another file system.
- On Linux, a copy does not keep access control lists (ACLs) and extended
  attributes, and hard links to one file become separate files. The same is true
  of a move to another file system. A move within one file system keeps all of
  them.

## Clipboard and drag and drop

**Ctrl+C**, **Ctrl+X**, **Ctrl+V** and dragging work for local files, archive
members and files on servers. Paste and drop start the same copy or move as F5
and F6, with the same questions and Undo.

- **Other programs.** Local files can be pasted and dropped into other programs.
  On Windows see the limits in [Windows](windows.md#windows).
- **Archive members and server files** (also mixed with local ones, as in search
  results) can be pasted and dropped only in lcmd, in any of its windows. To give
  them to another program, copy them to a local folder first.
- **Drag: move or copy.** Local files follow their file systems. Other items move
  within one server or archive and are copied between places. **Shift** moves,
  **Ctrl** copies.
- A move from a place that cannot delete (a ZIP archive, a read-only folder) is
  refused with the reason before anything happens.
- **Where a drop goes.** Onto a folder row or "..": into that folder (the row is
  highlighted). Onto a file or empty space: into the panel's folder. A folder
  cannot be dropped onto itself or into itself.
- **Text or an image** on the clipboard can be pasted as a new file, into local
  folders only.

**Pasting or dropping into a ZIP or TAR archive** adds the files as F5 does:

- Only local files; nothing can be moved in, and there is no Undo.
- For an existing name lcmd asks as usual (skip, rename, overwrite, overwrite
  if newer, smaller or larger, or skip if same size and date). All questions
  come before the archive is written, so Abort, or skipping everything, leaves
  it unchanged.
- Folders merge; a file never replaces a folder or the reverse.
- F5 shows no dialog here and follows "When files conflict" (Ask by default).
- An encrypted ZIP needs no password for this; the added files are not encrypted.
- Other archives and disc images refuse, with the reason. Images that lcmd
  changes in place (FAT, exFAT, NTFS and others) work like folders.

## Deleting and the trash

**F8** moves the marked items to the trash and asks first; **Shift+Delete**
deletes permanently. The question of F8 has "Always move to the trash and don't
ask again"; Preferences > General, "Confirm before deleting", switches the
question back on. Deleting permanently and deleting where there is no trash (a
server, an archive, administrator mode) always ask. Preferences > General also
has "Move deletions to Trash". In the right-click menu of an item the two are
**Move to trash** and, under **More**, **Delete permanently**. Where there is no
trash, **Delete permanently** is at the top level.

### Trash

The **Trash** command (Commands menu, Places, command palette; no default key,
bind one in Preferences > Keyboard) opens the trash in the active panel. Each
item shows its name, size, the folder it was deleted from ("Original location")
and when it was deleted; sorting by Date uses the deletion time. Folders in the
trash can be opened and read, but nothing there can be changed: copying or
moving into it, renaming and creating are refused.

| Action | What it does |
|---|---|
| **Restore** (Files menu, context menu, command palette) | Moves the marked items back to where they were |
| **F5**, **F6** | Copies or moves items out. They keep their own permissions and modification time. A symbolic link stays a link, unless "Copy what symbolic links point to" is on |
| **F8**, **Delete** | Deletes the selected items for good, after a confirmation that says "permanently" |
| **Empty trash** (Files menu, context menu of the panel) | Deletes everything, after a confirmation with the number of items |

**Restore** creates a missing folder again. It never overwrites without asking:
if the name is taken, you get the usual question. A folder is merged into the
existing one, and nothing that is only there is removed. What an "if newer"
(smaller, larger) rule keeps stays in the trash and is reported as skipped. A
file and a folder never replace each other: skip one or rename. If the recorded
original location is not an absolute path or contains `..`, that item is refused
with an error and the rest are restored.

**Deleting for good never enters a mount** (Linux). A folder is not deleted while
a disk, a share or another folder is mounted at it or somewhere inside it: lcmd
names the mount point and removes nothing. The same holds for the source of a move
to another disk: it stays, and nothing of it is copied.

**Deleting from the trash** makes read-only folders inside a trashed folder
writable for you first. Symbolic links are removed, their targets are never
touched. Folders of other users are not changed. An item that cannot be removed
completely is reported and stays in the trash.

**Enter** on a symbolic link in the trash opens nothing; restore it or copy it
out first. Restore and Empty trash are greyed out outside the trash, and their
key says why.

**Split file**, **Combine files**, **Verify checksums**, creating checksums,
encoding and decoding are off for items in the trash: restore or copy them out
first.

**Which trash.** On Linux it is the standard desktop trash (your home trash and
the trash folders of other drives). Where GVfs offers `trash:///` (always in a
Flatpak), lcmd uses that. `LCMD_TRASH_BACKEND=system` or `gio` forces one.

**Moving to the trash never copies.** An item goes to the home trash when it is
on the same disk, else to the `.Trash-<number>` folder at the top of its own
disk. It is moved in one step, or nothing happens to it. A disk may have no
trash for an item: its top folder cannot be written to (and nobody made a trash
folder there), it is mounted read-only or with `x-gvfs-notrash`, or the item is
in a btrfs subvolume of its own. After the other items are in the trash, lcmd
then asks once for each reason whether to delete these permanently or to skip
them. A folder with another disk mounted inside it is only reported: unmount the
disk first.
(A Flatpak moves to the trash through the desktop, which reports such an item as
an error.)

A name of more than about 235 bytes leaves no room for the record the trash
keeps beside an item. The item is then stored under a shorter name, with its
extension; restoring and Undo give it the full name back.

A trash folder on a drive is used only when it is a folder of yours, not a link:
lcmd does not show, restore or empty anything through another one.

**Windows** uses the Recycle Bin (this page says "trash" for it). Its items open
only after a restore; lcmd says so on **Enter**. Folders in it
cannot be browsed, so they cannot be merged: a folder whose place is taken by
another folder stays in the Recycle Bin unless you rename it. What the Recycle
Bin does not take (files on a network share, larger than the bin, with a too long
path, or a name ending in a dot or space) stays where it is. After the others are
in the bin, lcmd asks once for each reason whether to delete them permanently.
Any other refusal, such as for a folder you have no right to, is an error said in
plain words, with the text of Windows under **Details**.

## Undo

**Ctrl+Z** (Files menu, command palette) reverses the last file operation done in
this window. Press it again to go back further, up to 20 operations. The menu
says what will be undone, for example "Undo move of 3 items". There is no redo.

An entry just removed from the settings, such as a bookmark, is taken back by
the same key while its notice shows, unless a file operation came after it; see
[Removing an entry and Undo](customization.md#removing-an-entry-and-undo).

The message after a move, a rename (also one made in the list with **F2** or
**Shift+F6**) or a move to the trash has an **Undo** button for that operation. Renaming several names one after the other leaves one
message, for the last one; **Ctrl+Z** still goes back through all of them. It works while nothing newer was done; otherwise it says so.

| Can be undone | How |
|---|---|
| Rename (F2, Shift+F6), multi-rename | Names are restored |
| Move (F6, drag and drop, paste after cut) | Moved back |
| Move to the trash (F8) | The same items are restored from the trash |
| New folder, new file, link, copy | The new item goes to the trash |

**Cannot be undone:** permanent deletes, anything that replaced existing data,
attribute changes, archive operations (pack, unpack, changes inside an archive),
a restore or move out of the trash, and copies with a mask. After a restore or a
move out of the trash, Ctrl+Z first says that it cannot be undone and names what
the next Ctrl+Z takes; restored items are no longer part of an older move to the
trash.

When a later job replaces what an earlier operation left somewhere (you copy a
file, then move the original onto that copy with Overwrite), that part of the
earlier operation can no longer be undone and leaves the history; so does a new
or copied folder in which a file was replaced. The menu says what Ctrl+Z takes
now.

- lcmd checks first that the item is still where the operation left it, with the
  same size and time (a moved folder is still a folder; a copied or new folder
  has the same contents). If another program changed it, that step is skipped,
  with the reason, and the rest is undone. A copy or new file that you edited is
  kept.
- A step that fails on an error, such as a full or failing disk, says so and
  stays in the history: the next Ctrl+Z tries it again. If it fails a second
  time, it leaves the history, so that the older operations can be undone.
- If the original place is taken again, lcmd asks (skip, rename, overwrite).
- Undo runs as a job, with progress and Cancel. After Cancel, the next Ctrl+Z
  goes on with the rest.
- In search results, duplicates or disk usage, the returned item's row comes
  back and the cursor goes to it.
- The history is kept only until you close lcmd.
- In a text field or the terminal, Ctrl+Z keeps its usual meaning.

## Creating and editing files

**F7** creates a folder; "a/b/c" creates nested ones.

**Shift+F4** (Files > New file…) asks for a name (default "new file.txt"),
creates an empty file in the active folder, puts the cursor on it and opens it
like F4. An existing name is never overwritten; lcmd offers to open that file.
It works in local folders and writable network locations (there the file is only
created, because editors need a local path), not in archives.

**F4** opens the file under the cursor (or the first marked file) in:

- the **External editor command** of Preferences > General, if set. `%f` or `{}`
  stands for the file; without them the file is added at the end.
- else your desktop's **default text editor** (the application for plain text),
  whatever the file's type is. A `.html` file opens in the editor, not in the
  browser.

If there is no default text editor, a notice offers **Choose application**. In a
Flatpak, the desktop portal opens the file with the application it picks, which
is not always a text editor. On Windows the default is the plain-text
application, or else Notepad.

## Creating links

**Ctrl+Shift+F5** (Files > Create link…) creates symbolic or hard links to the
marked items in the other panel's folder.

- For one item you can set the link name (default: the item's name; if the name
  is an existing folder, the link goes into it), the target, the type and, for
  symbolic links, an absolute or relative path.
- For several items you choose the folder, and one link is made for each.
- It runs as a job. An existing name gives the usual question; folders are never
  replaced.
- Hard links to folders or across file systems are refused, with the reason.
- The command needs a file system with links (local ones; some network
  locations grey it out and say why). On Windows symbolic links need Developer
  Mode or administrator rights.

## The right-click menu

A right click on an item (or the **Menu** key, or **Shift+F10**) opens its menu.
At the top are **Open**, **Open with**, **Unpack…** (archives), **Cut**,
**Copy**, **Paste**, **Pack…** (where there is no **Unpack…**), **Rename**,
**Move to trash**, **Properties** and **More**.

- **Open with** also has **Browse inside**, **Open as document** and **Open as
  administrator**, where they apply. Folders have no **Open with**: their **Open
  as administrator** is under **More**.
- **More** has **Copy full paths**, **Copy names**, **Delete permanently**,
  **Pack…** (archives), **Create link…**, **Calculate size** (folders), **Change
  attributes**, **Plugins** and, for files, **File tools** (compare by content,
  split and combine, verify checksums, mark duplicates).

Entries that do not apply to the item or to the location are left out. The menu
of an item in the trash, and of the empty space of a panel, have no **More**.

On Windows, **System menu** (last under **More**, and last in the menu of the empty
space) opens the menu of Windows itself, with the
entries of other programs. See [The system menu](windows.md#the-system-menu).

## Names and file lists

**Copy names** (**Ctrl+Alt+C**) and **Copy full paths** (**Ctrl+Shift+C**), in
the Mark menu and the context menu (under **More**), put the names or paths of the marked items on the
clipboard as text, one per line. Server and archive items give the location as
the panel shows it (a URI, or `archive.zip!path`). These keys work while a panel
has the focus; in the terminal and command line Ctrl+Shift+C copies selected
text.

**Save file list…** and **Copy file list…** (Mark menu and command palette)
export a list of files to a file or the clipboard. The dialog remembers your
choices:

| Choice | Options |
|---|---|
| Items | Marked ones, the item under the cursor if none, or the whole folder (in search results and branch view: the entries shown); with or without subfolder contents |
| Columns | name, full path, size, modified, attributes, comment, your custom columns; header row or not |
| Format | aligned text, one item per line, CSV, TSV |
| Sizes and dates | bytes or readable sizes; ISO 8601 or the panel's date format |

CSV follows RFC 4180 (lines end in CRLF). In TSV a tab, line break or backslash
in a name is written as `\t`, `\n`, `\r` or `\\`. Names are written as they are,
also those that start with `=`. Save proposes `file-list.csv` or `.txt`.
Archives and network folders work too.

**Names with line breaks or other control characters** are shown with a visible
mark (`␊` for a line break, `␉` for a tab) in panels, tabs and dialogs. Only the
display differs: copying, renaming, deleting and "Copy names" keep the real name.

## Opening files and running programs

**Enter** (or double click) opens a file with your desktop's default
application, or with what a launch rule or file association says (see
[Opening a file in another application](#opening-a-file-in-another-application)).
**Shift+Return** ("Open as document") always opens it as a document. E-mail
messages open in their application, too; **Ctrl+Page Down** looks
[inside them](archives.md#e-mail-messages).

**Files inside archives and disk images.** Enter unpacks the file to a temporary
folder and opens that copy; changes are not saved back. Pictures, PDF, plain
text, music and video open at once, and other files are asked about first: see
[Opening files from archives](archives.md#opening-files-from-archives). The
temporary files are private, in your cache folder, have no permission to run,
and are removed when lcmd quits.

### Running programs

Enter **runs** an executable file instead of opening it. Only files in a normal
local folder run, not files in archives, on servers or cloud storage, or in
result lists (search, branch view).

| System | A file is a program when |
|---|---|
| Linux | You may execute it (root needs any execute bit) **and** it starts with `#!` or is an ELF, Mach-O or PE binary (an AppImage is one) |
| Windows | Its extension is `.exe`, `.com`, `.bat`, `.cmd`, `.ps1` or `.msi` |

On Linux, a document that only has the execute bit (common on NTFS) is opened as
a document. So is a file on a file system mounted `noexec`, with a notice.
Some file systems invent permissions, typically `0755` for every file: FAT,
exFAT, SMB shares without Unix or POSIX extensions (or `cifsacl`,
`modefromsid`), and SMB, AFP, WebDAV, FTP and MTP places of GVfs (also through
its FUSE folder). Nothing there is a program, lcmd shows no Unix permissions for
them, and copies do not take the invented bits along.

**Launch rules** (Preferences > General; `[[programs.rules]]` in
`desktop.toml`) say what happens. They are checked in order; the first rule
whose kind and optional name mask match wins.

| Action | What it does |
|---|---|
| Run in a terminal window | A new external terminal that stays open until you press Enter |
| Run in the background | An independent process without input or output |
| Ask | Offers Run in terminal, Run, Open as document, Cancel |
| Open as a document | As for any other file |
| Open with… | Opens it with the application you choose |

The kinds are: script (`#!`), native program, AppImage, batch file, PowerShell
script, Windows program, Windows installer, any program, any file. By default,
scripts, batch files and PowerShell scripts run in a terminal window; binaries,
AppImages, `.exe`, `.com` and `.msi` run in the background; anything else asks.

- A program gets no arguments, and runs in the panel's folder. Names are passed
  as they are, never through a shell.
- The terminal window is your **external terminal**
  (`terminal.external_command`, which gets `-e` and the command; empty: the first
  installed terminal of your desktop), not the built-in one.
- In a Flatpak no system terminal can be started (unless your command is one
  inside the sandbox). "Run in a terminal window" then uses the built-in
  terminal, as do [user commands](customization.md#user-commands) set to run in
  an external terminal.
- **Run programs with Enter** (Preferences > General) turns running off; "Open
  with…" rules still apply.
- Errors (no terminal, the program cannot start) appear as a notice. A program
  without a better icon shows the executable icon.
- On Windows, a program that needs administrator rights is started as from
  Explorer: Windows asks for them, and after "No" nothing happens. That is so
  with Enter, **Open with**, launch rules, file associations, the editor and
  user commands, and with a shortcut marked "Run as administrator". lcmd does
  not get the output of such a program and does not wait for it to end.

#### Opening a type of file with a chosen program

Add a launch rule, set its kind to **Any file**, type a mask such as `*.log` and
choose the action **Open with…**. A chooser opens; nothing is started and your
desktop defaults do not change. A button in the rule shows the application and
changes it.

- An application from the list is stored by its desktop id
  (`app = "org.gnome.TextEditor.desktop"`), so updates keep it (on Windows its
  command line is stored).
- A **custom command** is stored as typed (`command = "typora %f"`, with the
  placeholders of file associations; its first word must be a program, not the
  file).
- **Any file** rules match programs too, and offer only "Open with…" and "Open as
  a document". Without a name mask they match every file, and the row warns you.
  The other kinds match programs only.
- **Order.** Enter takes the first matching launch rule. Without an "Open with…"
  rule, a document goes to the first matching **file association** (Preferences >
  General), then to the default application. So a rule "Any file" + "Open as a
  document" lets the associations decide and stops later rules.
- "Open with…" does not run the file. So it works on `noexec` file systems, with
  "Run programs with Enter" off and in result lists (where rules that would run a
  program are passed over).
- It works for remote files (only applications from the list; a custom command
  opens local files) and members of archives and disk images (unpacked to a
  temporary folder first). Cloud files open in the viewer.
- Folders, and archives and disk images that Enter browses like folders
  (Preferences > Archives), ignore the rules. Turn browsing off to give them one.
- If the application is gone, a notice names it and offers **Choose
  application**; no other program is started.
- In a Flatpak the host's applications cannot be listed, so only a custom command
  is offered, which can start programs inside the sandbox.

### Opening a file in another application

**Enter** (or a double click) on a document uses, in this order:

1. a matching [launch rule](#opening-a-type-of-file-with-a-chosen-program)
   with *Open with…*,
2. the first matching **file association** of Preferences > General (a mask such
   as `*.md` and a command; `%f` or `{}` stands for the file),
3. the default application of its content type.

If nothing is registered for the type, the **Open with other application…**
dialog opens.

To choose an application yourself, use the context menu's **Open with** submenu:
it lists the applications for the file's type and ends with **Open with other
application…** (and **Browse inside** and the other ways to open the item).
That command is also in the command palette and on **Shift+F3**.
Both take the marked files. Marked files of one content type are opened by one
application; with different types only the file under the cursor is opened.
A file of cloud storage, of a server reached with lcmd's own SFTP or FTP client,
or of a place of a plugin, is copied to a temporary folder first and opened from
there, as with **Enter**: no other program can read its address. Changes to the
copy are not sent back. Several such files marked are asked about once, copied
together and given to the application in one start; a file that cannot be copied
is left out.

In the dialog, the "Recommended" applications come first, then all others. Type
to filter the list (every word must be in the name), move with **Up** and
**Down**, and press **Enter** or double-click to open. **Esc** clears the
search, then closes the dialog. The **Custom command** field takes a command
line with the same `%f` and `{}` as the associations: a `%f` argument of its own
receives all files, one inside a longer argument starts one process per file,
and without a placeholder the files are added at the end.

**Always use this application** remembers the choice:

- For a file with a specific content type, the application becomes the default
  for that type (`~/.config/mimeapps.list`).
- For a file without one (such as text without an extension), and for every
  custom command, lcmd adds a file association of its own for the extension or
  file name.
- On Windows every choice becomes a file association of lcmd, because Windows
  lets no program change its defaults. The switch is greyed out for Store apps.

A failure to start or to set the default is shown as a notice.

**Windows.** Store apps (Paint, Photos, Notepad) are listed for the types they
are registered for and are started as from Explorer. A program registered with
a file placeholder without quotes (`tool.exe %1`) gets a name with spaces in
pieces, from Explorer too: quote it in its registration (`"%1"`) or add a file
association.

**Flatpak.** The applications of your system cannot be listed or made the
default, so **Open with other application…** shows the desktop's own chooser for
the file under the cursor. The desktop decides whether it remembers the choice.

## Properties

**Alt+Return** opens the properties of the marked items:

- **General:** name (you can rename it), type, size, and dates: modified,
  accessed, created, and changed where the file system keeps it.
- **Permissions:** Unix permissions with owner, group and special bits, in octal
  and symbolic form, modification time, and the option to apply to folder
  contents. With several items a box can stay "mixed". On Windows file systems:
  the Windows attributes.
- **File system** properties.
- **Metadata:** images, audio, video (MP4/QuickTime, Matroska/WebM, AVI,
  MPEG-TS, Ogg Theora: tracks, codecs, resolution, frame rate, channels,
  languages), text (with the `#!` interpreter of scripts), PDF files, executables
  (ELF, PE/COFF, Mach-O: type, architecture, linked libraries, Windows version
  information),
  [certificates and keys](viewer.md#certificates-and-keys).
- The [comment](#file-comments) of the item.

## File comments

Every file and folder can have a short comment, as in Norton Commander and Total
Commander. **Alt+Z** ("Edit comment…", also in the Files menu, command palette
and Properties) edits the comment of the marked items. **Ctrl+Enter** or Save
writes it, **Esc** cancels, and an empty text removes it. Several items get one
comment together; the field starts empty when their comments differ, and
nothing changes if you change nothing. Inside archives, in read-only locations
and in result views (search results, disk usage) the command is disabled, and
its tooltip says why.

**Seeing comments.** The status bar shows the comment of the item under the
cursor, and Properties has a Comment row with an edit button. The **Comment**
column is off by default (add it with **Add column…** in Preferences > Panels and
layout > View modes, or with `{ id = "comment" }` in a view mode). It shows the comment on one line (line
breaks as ` ⏎ `) with the full text as tooltip, and sorts by the text (entries
without a comment first). It takes the free width of the panel (at least about
six characters), and the Name column keeps at least five, so a narrow panel
scrolls sideways.

**Searching.** The search window has the filter **Comment contains** (Filters),
which ignores case and works for local folders. The panel's quick filter matches
names only.

### Where comments are kept

Preferences > File operations > "Keep file comments in" (`comments.storage`):

**A `descript.ion` file in each folder** (the default), the format of 4DOS,
Total Commander, FAR and Double Commander.

- One line per file, `name comment`; a name with a space is in double quotes. A
  comment of several lines is one line with `\n` for the breaks (a backslash is
  `\\`) and the two bytes `0x04 0xC2` after it.
- The file name is found in any case (`DESCRIPT.ION`). Names match exactly first,
  then ignoring case. Where a file system tells `A.txt` from `a.txt`, each keeps
  its own comment.
- It is a hidden file, listed only while hidden files are shown. On Windows a new
  one gets the hidden attribute.
- lcmd writes UTF-8 with a byte order mark and CRLF line ends, which Total
  Commander and Double Commander read. It works in local folders and on network
  locations (SFTP, SMB and others).
- Lines of other programs, entries for missing files and the order of lines are
  kept. The file is removed with its last comment.
- Old files that are neither UTF-8 nor marked are read in the code page of
  "Encoding of old comment files" (`comments.legacy_encoding`). Automatic picks
  Windows-1250 for Polish, Czech, Slovak, Hungarian, Croatian, Slovenian and
  Romanian, Windows-1251 for Russian, Ukrainian, Belarusian and Bulgarian, and
  Windows-1252 otherwise. You can choose any Windows or DOS code page.
- A file over 4 MiB is ignored, and comments are cut at 32 K characters.

**The extended attribute `user.xdg.comment`** (Linux, local files only). The
file keeps it when moved or copied by tools that keep attributes. The comment of
the item under the cursor is always read; other rows only while the Comment
column is shown or sorted by (the first 5,000 rows of a folder). Servers,
archives and file systems without user attributes show nothing and cannot be
edited.

### Comments follow their files

"Keep comments with their files when copying, moving or deleting"
(`comments.keep_in_sync`, on by default):

- **Copy** gives the copy the comment under its (possibly new) name. An
  overwritten file gets the comment of its source, or none. A skipped file keeps
  both.
- **Move** and **Rename** (also multi-rename) take the comment along, and so
  does undoing them.
- **Delete** (also to the trash) removes it. Restore does not bring it back.
- A folder's own comment is stored in its parent. The comments of files inside a
  copied or moved folder travel with its `descript.ion`. A `descript.ion` that
  you mark together with other files is not copied: only the entries of the
  copied items are written. With the extended attribute, it is copied for local
  files, also inside folders.
- Comments are not carried into or out of archives, or by folder synchronization.
- A comment that cannot be written never fails the job; the job report says so.

## Windows and the saved session

**What the windows share:** settings, bookmarks, dialog histories (copy targets,
patterns, searches, command lines), the job queue with one Undo history, and the
connections to servers. A job's questions, progress and notices appear over the
window that started it, or over another if that one was closed. A job goes on
when its window is closed; it is cancelled only when the last window closes.

**Closing.** Closing the last window quits lcmd. **Quit** at the end of the main
menu (**Ctrl+Shift+Q**, "Quit lcmd" in the command palette) closes all windows
at once. Both ask first if operations
are still running (they would be cancelled), a program still runs in a
[terminal](terminal.md#closing-while-a-program-runs) or edits of compared files
or properties would be lost. Closing one of several windows leaves operations
running and asks only about the program in its terminal and unsaved work in
that window.

**Logging out** of the desktop while such work is there does not end it
unnoticed. KDE Plasma closes the windows, so lcmd asks as above, and Plasma
waits two minutes for the answer. Cancel in lcmd keeps the work going, but only
"Cancel Logout" in Plasma's own notice stops the logout. GNOME does not close them:
it shows its own dialog, which names lcmd and what would be lost in a few words,
such as "Copy, terminal: make, unsaved edits". Choose Cancel
there to keep working. "Log Out", or waiting until the dialog's countdown ends,
ends lcmd without asking; it then cancels the operations and removes their
unfinished files. GNOME gives it only a few seconds: when a slow disk is still
writing, a half-copied file stays behind, and the next start of lcmd
[removes it](#unfinished-files-of-an-earlier-run). On Windows lcmd does not tell
the logout.

**Desktops that ask nobody**, such as niri and sway, end at once when you log
out and take lcmd with them. The next start tidies up.

**Shutting down** without a question (`systemctl poweroff`, or the menu of such
a desktop) also ends the operations. Where systemd manages the logins, lcmd
delays the shutdown for up to five seconds to cancel them and remove their
unfinished files. It never prevents one. The Flatpak cannot do that; it tidies
up at the next start.

**What comes back.** The session file holds each window's panels, tabs,
histories, marks, size and, where the system allows, position.

- The next start restores only the window you closed last (after Quit, the one
  you used last).
- Preferences > General > "Restore all windows at start"
  (`general.restore_all_windows`, off by default) restores every window open when
  you chose Quit lcmd. Windows you closed one by one are not restored.
- A tab whose folder is gone opens the nearest folder above it, with a notice. A
  drive or share that is only not mounted keeps its tab.
- The session is saved when lcmd quits or is told to end (SIGTERM, SIGHUP), and
  at most 5 minutes after a change.
- Panel layout and view modes are settings; they are saved from the window you
  used last.

**From a terminal:** `lcmd --new-window [LOCATION...]` opens a new window in the
running lcmd (first location in the left panel, second in the right, more as
tabs on the right). Without `--new-window`, the locations open as new tabs of
the last active window. If lcmd is not running, it just starts.
