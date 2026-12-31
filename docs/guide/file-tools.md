# File tools

Tools for renaming many files, checking and finding files, seeing what takes up
space, splitting and encoding files, and comparing them.

| Tool | Where | Key |
|---|---|---|
| [Multi-rename](#multi-rename) | Files menu | **Ctrl+M** |
| [Create or verify checksum files](#checksums) | Files menu | none |
| [Find duplicates](#find-duplicates) | Commands menu | none |
| [Disk usage](#disk-usage) | Commands menu | **Alt+Shift+F7** |
| [Split or combine files](#splitting-and-joining-files) | Files menu | none |
| [Encode or decode files](#encoding-and-decoding-files) | Files menu | none |
| [Compare by content](#comparing-files) | Commands menu | none |
| [Compare folders](#comparing-folders-quickly) | Commands menu | **Shift+F2** |
| [Git status](#git-status) | Status bar and a column | |

All commands are also in the command palette. You can give any of them a key in
Preferences > Keyboard.

## Multi-rename

To rename many items at once, mark them and press **Ctrl+M** (without marks, the
item under the cursor is renamed). A preview shows the new names as you type and
marks what changes. **Ctrl+Enter** renames.

The page stays open afterwards. A line above the list says how many items were
renamed and has **Undo**; **Results…** shows the old and new names.

- **Masks** as in Total Commander (`[N]`, `[N2-5]`, `[E]`, `[C10+5:3]`,
  `[Y]-[M]-[D]`, upper and lower case, and more). The menu next to each mask
  inserts them.
- **Details of photos, music and video** in names, such as
  `[=media.date_taken:Y-M-D]` or `[=media.track:2] - [=media.title]`. A file
  without the value keeps its name.
- **Expressions and a script** (`[=expression]`), search and replace (wildcards,
  `|` pairs, regular expressions), case and counter options.
- **Several steps** that work on each other's result, and moving items into
  subfolders (`[Y]/[M]/[N]`).
- **Presets** and scripts can be saved, loaded and deleted (with
  [Undo](customization.md#removing-an-entry-and-undo)). Sort the items or move
  them to set the order of the counter.

A long rename shows its progress and can be cancelled. What was renamed can be
undone, in the tool or later with **Undo last multi-rename**. The result list can
be copied. Only items in local folders can be renamed this way.

![The Multi-rename page](../screenshots/multi-rename.png)

All masks and options are in the
[Multi-rename reference](../MULTI_RENAME.md).

## Checksums

A checksum file lets you check later that files are unchanged.

**To create one**, mark files or folders (or put the cursor on one) and choose
Files > **Create checksum file…**. Folders are read with everything in them.
You can write one file for all of them (`<folder>.sha256`, you can edit the
name) or one `<file>.sha256` per file. The algorithm is SHA-256, SHA-512, SHA-1,
MD5 or BLAKE3.

The checksum file goes into the panel's folder. If that cannot be written to (an
archive, a read-only disk), it goes into the other panel's folder; to verify it,
move it to the folder of the files. An existing file of that name is replaced.

A checksum file tells the names and sums of its files, so on Linux it is as
private as they are: if only you may read one of them, only you may read the
checksum file.

**To verify**, mark checksum files and choose Files > **Verify checksum
file…**, or **Verify checksums…** in the context menu of a checksum file (under
**More > File tools**). lcmd
reads `*.sha256`, `*.sha1`, `*.sha512`, `*.md5`, `*.sha256sum`, `*.md5sum`,
`SHA256SUMS`, `MD5SUMS` and similar files, in GNU form (`<hex>  <name>`, with
`*` for binary, `\`-escaped names, `#` comments, Windows line ends) or BSD form
(`SHA256 (name) = <hex>`). The results show each file as OK, failed, missing,
unreadable or an invalid line, with counts. **Select failed files** goes to the
folder and marks the files whose content differs.

Names are relative to the folder of the checksum file. Absolute names and names
with `..` are shown as invalid lines and are never read. Both commands run as
jobs you can cancel, and work in archives and on network places that can be
read.

**Verifying copies.** Preferences > File operations > "Verify files after
copying" (off by default) reads the source and the copy again after a copy, or a
move that copies data, and compares them. A difference is an error for that
file. Copying takes longer, as every file is read a second time.

## Find duplicates

Choose Commands > **Find duplicates…** to find files that are the same. It
searches the marked folders and files of the active panel, or else its folder,
always with subfolders.

| Option | Meaning |
|---|---|
| Same content (default) | Files are duplicates when their contents are equal |
| Same name and size | Fast, nothing is read, but different files can match |
| Include empty files | Off by default (all empty files would form one group) |
| Ignore files smaller than | A minimum size in KiB |
| Hidden files | By default as the panel shows them |

Symbolic links are not followed or counted. Names that are hard links to one
file count as one file. Unreadable folders and files are skipped and counted in
the result.

The result opens in the active panel like search results: one row per file with
its full path, size and date, the group that wastes the most space first. The
status line says "N groups, N files, N MiB can be freed".

- View, open, copy, move and delete (to the trash where there is one) work on
  the rows. A file that is removed disappears, and so does a group left with one
  file.
- To mark what to delete, use Mark > **Mark all but the first in each group** or
  **Mark all but the newest in each group** (also in the context menu of a row,
  under **More > File tools**).
- When a delete would take every copy of some files, lcmd asks once, with
  **Keep one of each** and **Delete all**. When the files go to the trash,
  **Delete all** moves them there at once; before a permanent delete the usual
  question follows.
- **Ctrl+R** (or the refresh button in the line above the list) checks the
  result again without searching again.
- **Esc** (or the × in that line) returns to the folder you started from.

## Disk usage

Press **Alt+Shift+F7** to see what takes up space. The dialog asks for:

- the folder (the folder under the cursor, else the panel's folder),
- how many of the biggest items to show (5 to 500, default 20),
- direct contents only, or the biggest files and folders at any level,
- whether to follow symbolic links (off by default),
- mounted volumes: stay on this file system, skip mount points, or cross into
  other file systems,
- which size to add up: file size (default), or disk usage (the space the files
  occupy).

**Enter** starts and **Esc** cancels. The choices are remembered. While the scan
runs, the panel shows the items and bytes counted so far. The scan belongs to
its tab: it goes along when the tab moves to the other panel or to another
window, and closing the tab stops it.

The result opens in the active panel: the biggest items first, each with a bar
behind its name for its share of the total, and a last row "Others (n items)"
for the rest. At any level, a folder and items inside it can both be listed. The
line above the list shows the folder, the total and the number of items. Its
controls change the view and the number of items without a new scan.

| Key | What it does |
|---|---|
| **Enter** on a folder | Show that folder's usage |
| **Backspace** | One folder up |
| **Enter** or **Right** on Others | The next batch of items |
| **Left** or **Backspace** in a batch | The previous batch |
| **Ctrl+Shift+U** | Show the real content of the item under the cursor in the other panel |
| **Esc**, **Alt+Shift+F7** | Leave the view (**Esc** first cancels a scan or closes the quick filter) |

Copy, move, delete, rename, view and other commands act on the real files, and
the totals follow. Results are cached, so the same scan (or one of a folder
inside it) opens at once; **Rescan** scans again. Hard links are counted once,
and link loops end.

## Splitting and joining files

**To split** the file under the cursor, for example for a FAT32 stick, choose
Files > **Split file…**. The dialog asks for:

- the folder (the other panel's by default; see [below](#the-target-folder)),
- the part size: 1.44 MB floppy disk, 100 MB, 650 MB or 700 MB CD, 4095 MB for
  FAT32, 4.7 GB DVD, or your own size in KiB, MiB, GiB, KB, MB or GB,
- "Create a checksum file" (on by default).

The parts are `name.ext.001`, `name.ext.002` and so on. Next to them is
`name.ext.crc` with the name, size and CRC-32 of the file, in Total Commander's
format. The checksum option adds `name.ext.sha256` of the original.

Existing files with these names are handled by the usual conflict dialog; a part
cannot be renamed, so Skip or Rename for a part skips the whole split. A
cancelled or failed split removes the parts it wrote and loses no older part; a
part that had already replaced an older one stays. A part, like a combined,
encoded or decoded file, appears under its name only when it is complete.

A file split into fewer parts than before leaves older parts with higher numbers
(such as `name.ext.003`), and joining would use them. lcmd asks about them, with
"Keep" as the default and "Move to trash" ("Delete permanently" where there is no
trash). Only files numbered on from the new parts count, so a `name.2024` beside
them is not touched.

**To join**, put the cursor on a part (any `name.001`, or the `.crc` file) or
mark several parts, and choose Files > **Combine files…** (also in the context
menu of a part). lcmd finds all parts of that name and asks for the folder (the
other panel's by default) and the file name. A missing part is reported before
anything is joined.

The result is checked against the `.crc` and `.sha256` files and a message says
what was verified. On a mismatch the joined file is kept and you are offered to
delete it. A file that was to be overwritten is then left as it was, and the
joined file is kept beside it under another name. Names in a `.crc` file must be
plain file names, without folders.

Both work with parts in archives and on network places that can be read and
written.

On Linux, what Split, Combine, Encode and Decode write on this computer is never
open to more people than what it is made from: parts of a file that only you may
read are readable by you only. It is never executable.

### The target folder

Split, Combine, Encode and Decode ask where to write in the same kind of field.
Type a folder relative to the one of the active panel, a full path, `~` for your
home folder or the address of a server (such as `sftp://host/folder`). A folder
that does not exist yet is made, with its parents. The arrow next to the field
(or Alt+Down) lists earlier targets; this is the history of Copy and Move.

## Encoding and decoding files

**To encode** the marked files (or the one under the cursor) as text, choose
Files > **Encode file…**.

| Format | File |
|---|---|
| Base64 | `name.b64`, in lines of a length you choose, or one line |
| UUE | `name.uue` |
| XXE | `name.xxe` |
| yEnc | `name.yenc` |
| MIME | one `.eml` message with all files as attachments |

You can also choose the folder (the other panel's by default) and split the text
into parts of a number of lines, KiB or MiB (`name.b64.001`, `name.b64.002`;
yEnc parts are real yEnc parts with their own CRC-32). The choices are
remembered.

**To decode**, choose Files > **Decode file…**, choose the folder (the other
panel's by default, so Enter is enough; see [above](#the-target-folder)). The
format is recognised by itself. Marked parts are read in name
order and joined, an input may hold several files, and a `.eml` message gives
every attachment and inline part that has a file name.

A file name in the input that is a path, goes up with `..`, has a drive or
control characters (or is a reserved name such as `CON` on Windows) is not used;
it is reported and the other files are still written. Damaged input (wrong
characters, a CRC-32 mismatch, a missing end line or yEnc part) is reported as an
error, and what could be decoded is kept. A damaged result never replaces a file
that is there already, whatever you answered: that file stays as it was.

## Comparing files

**Compare by content** (Commands menu, **More > File tools** in the context menu
of a file) shows two files
side by side. lcmd picks them in this order:

1. two files marked in the active panel,
2. else one file in each panel (the marked one, or the one under the cursor),
3. else the file under the cursor and the file of the same name in the other
   panel's folder.

Text files are shown in two panes where you can copy changes across and save;
other files as rows of hex bytes. **Esc** returns. Files in archives or on
remote locations can be compared but not saved. The keys and buttons are in
[Looking at the differences](synchronize.md#looking-at-the-differences). The
view opens in the main window or in its own, as set in Preferences > Windows >
"Open synchronize folders". To compare whole folders, use
[Synchronize folders](synchronize.md).

## Comparing folders quickly

Press **Shift+F2** (**Compare folders**) to mark in both panels what differs.
This replaces the current marks:

- files and folders that are in one panel only,
- of a file in both panels, the newer one (both, if the times are equal and the
  sizes differ).

Folders in both panels are not compared, and only the items shown (after the
filter and the hidden files setting) count. Names are matched as the file systems
do (not case-sensitive on Windows volumes, FAT and exFAT), and times closer than
the file systems can tell apart are equal.

A message says how many differences there are. When there are none it says "No
differences in this folder", clears the marks and offers **Synchronize…**, which
also compares everything below. Search results, branch views, Disk usage, and
folders that could not be opened or are still loading cannot be compared.

## Git status

In a folder of a Git working tree, the status bar shows the branch
(`branch main`, or `detached at abc1234`), how far it is ahead of and behind its
upstream (`↑2 ↓1`), and `changes` while there are uncommitted changes. Nothing is
shown outside a repository, on remote or archive locations and on network mounts.

The **Git** column is off by default. Add it with **Add column…** in Preferences >
Panels and layout > View modes (or add `{ id = "git" }` to a view mode).

| Symbol | Meaning |
|---|---|
| `M` | Modified (staged or not); on a folder: something below it is changed |
| `A` | Added to the index; a copied file |
| `D` | Deleted |
| `R` | Renamed (the tooltip names the old path) |
| `?` | Untracked (also everything in an untracked folder) |
| `!` | Ignored (dimmed; also everything in an ignored folder) |
| `U` | Merge conflict (on a folder: a conflict below it) |

A folder with several kinds of changes shows `M`, or `U` if there is a conflict.
Ignored files do not count as changes. Click the column header to sort by status,
changed items first.

The status comes from the `git` program and is read in the background, so the
file list never waits for it. It is updated when the panel reloads and after a
commit, checkout or staging done elsewhere (not on network file systems).
Nothing is shown if `git` is not installed (Git for Windows works), takes more
than 5 seconds, or refuses the repository (for example one owned by another
user). Preferences > Panels and layout > "Show Git status"
(`panels.git_status`) turns off the column and the branch.
