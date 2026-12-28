# Synchronizing folders

**Synchronize folders** (**Ctrl+Shift+Y**, Commands menu, command palette)
compares two folders, shows what is different and lets you decide, row by
row, what to copy and what to delete. Nothing happens until you press
**Synchronize**.

- [The steps](#the-steps), [Options](#options) and
  [The result list](#the-result-list)
- [Deleting](#deleting),
  [changes since the comparison](#what-changed-since-the-comparison)
  and [errors](#when-something-cannot-be-copied-or-deleted)
- [Type mismatches](#resolving-type-mismatches) and
  [names that differ only in case](#names-that-differ-only-in-case)
- [Keys](#keys), [looking at the differences](#looking-at-the-differences) and
  [recipes](#recipes)

![The synchronize page](../screenshots/synchronize.png)

It opens inside the main window; Preferences > Windows > "Open synchronize
folders" opens it in its own window instead.

## The steps

1. Check the two folders. They start as the folders of the two panels; type
   another path or a remote address, or use the folder button in the field.
   The button between them swaps the sides.
2. Choose what to compare under **Options** (below) and press **Compare**
   (or **Enter** in a folder field). Rows appear as they are found; **Stop**
   (or **Esc**) ends the comparison early.
3. Look at the list. Change the planned action of rows you do not agree with.
4. Press **Synchronize**. The copies and deletions run as jobs in the
   background (see the jobs list in the header bar). When they are done, open
   Synchronize folders and press **Compare** again to check that nothing is
   left.

A folder may be the address of a server, such as `sftp://host/folder`: one that
is not connected yet is connected when you press **Compare**, with the saved
login or the password dialog.

A folder cannot be synchronized with itself or with a folder inside it.

## Options

| Option | Meaning |
|---|---|
| **Recursive** | Compare subfolders too (on by default). With it off only the direct contents of the two folders are compared. |
| **Ignore hidden** | Skip files and folders whose names start with a dot. |
| **Follow symbolic links** | Off: links are compared and copied as links. On: a link counts as the file or folder it points to (local folders only). |
| **Compare by** | How two files with the same name are judged to be the same (below). |
| **Date tolerance (seconds)** | Two dates that differ by no more than this are equal. Default 2. |
| **Mask** | Only compare names that match, for example `*.txt` or `*.jpg;*.png` (the same masks as in marking and search). |

Options that are not at their default show as chips beside the button; click
one to reset it. Above the list, **Show** filters by status (*All*, *Only
different* (the default), *Only left*, *Only right*, *Changed*, *Same*, *Left
newer*, *Right newer*, *Type mismatch*, each with its count), and the field
beside it filters by name; you can also just start typing in the list. Filters
only hide rows; they keep their actions.

### Compare by

Files that exist on both sides are compared like this:

| Compare by | Two files are the same when | Use it for |
|---|---|---|
| **Name** | both exist (nothing else is looked at) | seeing which names are missing on one side |
| **Size** | their sizes are equal | a quick check; misses edits that keep the size |
| **Date and size** | their modification times are within the tolerance and their sizes are equal | the usual choice; fast |
| **Content** | their bytes are the same (both files are read) | an exact check; slow for big folders |

If two files are not the same and their dates differ by more than the
tolerance, the newer one wins, whatever the sizes. If the dates are equal but
the files differ (in size or content), neither side is newer and the row is
**Different**: lcmd does not guess and plans to skip it. Choose the direction
for that row, or mark several and choose it for all of them at once. A size
that a server does not tell is not a difference.

FAT and exFAT cannot store a date before 1980: a file copied there gets
1 January 1980 (local time). That date on such a drive counts as the same as any
earlier date on the other side, so the old file is not offered for copying back.

Folders that exist on both sides are the same. Links are the same when they
point to the same target.

## The result list

Each row has the path relative to the two folders, the size and date of each
side, the planned **action** in the middle and the **status**. The newer side is
bold. Rows are listed in the order of the panels (`file-2` before `file-20`).
Click a column header to sort. In a narrow window the dates and then the
sizes are left out (the dates stay in the size tooltips).

| Status | Meaning | Planned action |
|---|---|---|
| Only left | exists only on the left | Copy → (to the right) |
| Only right | exists only on the right | ← Copy (to the left) |
| Left newer | on both, the left one is newer | Copy → |
| Right newer | on both, the right one is newer | ← Copy |
| Same | nothing to do | Skip |
| Different | on both and different, but neither is newer | Skip |
| Type mismatch | a file on one side, a folder (or a link) on the other | Skip |
| Name clash | the name differs only in case from others and a side does not tell them apart (see [below](#names-that-differ-only-in-case)) | Skip |
| Not readable | a folder that cannot be listed (no permission, a damaged disk), or with **Content** a file that cannot be read | Skip, and no other action |

What is in a folder that is not readable is not listed. It counts neither as
empty nor as missing: nothing below it is copied or deleted, and deleting a
folder that holds it is refused.

Click the action of a row, or press **Ctrl+T**, to step through **Copy →**,
**← Copy** and **Skip** (only those that make sense for the row). This never
reaches a deletion or a replacement; choose those with their keys or from a
menu.

Rows can be selected as in a file list (click, Shift+click, Ctrl+click). The
context menu works on all selected rows at once:

- **Compare side by side** (see below),
- an action to set: *Copy →*, *Copy ←*, *Delete left*, *Delete right*, *Skip
  (do nothing)* or *Default action* (back to the suggestion of the table
  above),
- **Select all**, **Select none**, **Invert selection**,
- **Select by status** and **Select by action**, to select, for example, every
  *Right newer* row,
- **Copy path**.

The buttons under the list and their menu do the same for the selection.

The line at the bottom summarises the plan: how much will be copied, how many
deletions are chosen.

Copied files and new folders get the modification times and the permissions of
their sources, as with "Preserve permissions & times" in the Copy dialog; a
private file is never open to others, also not while it is copied. The owner
can write into the copy of a read-only folder, so that it can be synchronized
again. On Windows the attributes are kept except Read-only. A drive or server
that cannot store permissions goes without. Permissions are not compared: files
that differ only in them are the same.

### Deleting

Deleting is never suggested. You choose it yourself with **Alt+Left** (on the
left side), **Alt+Right** (on the right) or a menu; such rows are red with a
trash icon.
Before the job starts, lcmd asks "Permanently delete selected items?"
and states the number of deletions; they do **not** go to the Trash.
Deleting a folder removes everything in it. If a mask or *Ignore hidden*
hides files in a folder you want to delete, lcmd refuses to delete that
folder, so nothing you could not see is lost.

### What changed since the comparison

The list shows the folders as they were when you pressed **Compare**. Right
before the job copies over or deletes an item, it looks at that item again. An
item that is no longer as compared is left alone, the job goes on and ends as
partly done, naming it: "changed since the comparison; compare again".

- The item to be overwritten or deleted must be as it was: still absent, or of
  the same kind, size and date (dates within the **Date tolerance** count as
  the same). On a drive that ignores the case of names, a new file under
  another spelling counts too.
- The source of a copy must still be there and of the same kind. A source that
  was only edited is copied as it is now.
- A folder to be deleted is read once more. If it has gained an item, or one in
  it has changed, nothing in it is deleted.
- A folder that replaces a file, or is replaced by one, was never listed, so
  only its own date is checked: a change directly in it is noticed, one deeper
  down is not.

On an FTP server that gives only approximate dates in its listings (one without
`MLSD`, such as vsftpd), dates within a day count as the same, so a file there
that changed but kept its size is not noticed. No check can close the short
moment between looking at an item and writing it.

### When something cannot be copied or deleted

The job asks about that item (**Retry**, **Skip** or **Abort**; "Apply to all
errors of this kind" covers the later ones like it) and goes on with the rest. To protect what is
on the other side:

- Once something could not be copied, also because it changed since the
  comparison, nothing more is deleted or replaced in that run. A deletion may be
  of the old version of the very thing that failed (a renamed folder, say).
  Copies still run.
- A replacement never loses the old item before the new one is complete (see
  [Resolving type mismatches](#resolving-type-mismatches)).

The job ends as partly done and lists what was left out. Deletions that ran
before the failure stay done (rows run from the top folders down, by name).
Put the problem right, then compare and synchronize again.

### Resolving type mismatches

A type mismatch (a file against a folder, or a link against a regular item) is
skipped until you resolve it. Choose *Copy →* or *Copy ←* (**Ctrl+Right**,
**Ctrl+Left**, or a menu) and the row becomes **Replace with left** or
**Replace with right**: the item from the chosen side takes the place of the
item on the other side. The summary line counts the replacements, and the
confirmation before the job (with a red button) states how many items are
replaced and that folders go with their contents. Rows below a replaced folder
are set to *Skip* automatically, and a note tells you so. A folder that
replaces a file is copied as a whole, so this is refused while a mask or
*Ignore hidden* is on, or when links are followed. Replacing is refused where
deleting is (a read-only folder, an archive that cannot be changed).

The old item is not deleted first. The job:

1. renames it to a free name beside it, `name.lcmd-old` (or `name.lcmd-old-2`,
   and so on), which you see in the folder while the job runs,
2. copies the new item under the old name,
3. deletes the old item, permanently (a folder with everything in it; a link
   itself, never what it points to).

If the new item cannot be copied in full (also when you **Skip** one file of a
folder), or you cancel or abort the job, what was copied is removed and the old
item gets its name back. Because both exist for a while, the target needs
**free space for the new item in addition to the old one**.

- An old item that cannot be renamed is not replaced. That includes a folder on
  storage without real folders (S3 and Azure Blob containers): delete it
  first, then synchronize again.
- If the old item cannot be moved back (a lost connection, say) or cannot be
  deleted after the copy, the job says under which name it is now.
- If lcmd or the computer stops in the middle, the old item is still there as
  `name.lcmd-old`, and there may be an unfinished new one under its name.
  Check, remove the unfinished one and rename the old one back.

### Names that differ only in case

Two folders on file systems that tell case apart (ordinary Linux disks) are
always compared case-sensitively: `File.txt` and `file.txt` are two different
files there, and nothing below applies.

Some file systems ignore the case of names (FAT and exFAT drives, NTFS, most
Windows shares). When either side is one of them, `Case.txt` on the left and
`case.txt` on the right are **one pair**: a single row showing both spellings
(`Case.txt ↔ case.txt`), compared like any other two files. Folders pair the
same way at every level, and what is in them is compared.

**Copying gives the destination the source's spelling**, in either direction:
`File.txt` copied over `file.txt` leaves `File.txt`. The contents are replaced
first, then the name is changed; if only the change of the name fails, the copy
stays under the old name and the job says why. On a destination that tells case
apart, a file that has the new name by then is never written over.

- A pair that is otherwise the same is **Same** and skipped. Choose *Copy* on
  it (file or folder) and only the name changes: the action reads **Rename →**
  or **← Rename**.
- A folder keeps its name while only things in it are copied; new items go
  into it as it is spelled. It takes the source's name when the folder's own
  row is copied, after its contents.

A side that tells case apart may hold several such names (`a.txt` and `A.txt`).
The one spelled exactly like the other side's is paired. The others are listed
as **Name clash** and skipped: they cannot be copied over the pair, and the
tooltip of the status says why. They can still be deleted on their own side. If
none is spelled exactly, none is paired or copied: rename them first. If the
other side has none of them, you may copy one of them (the job refuses two).
The summary line counts the clashes that are left out.

**Mask** and **Ignore hidden** leave files out of the comparison, but not one
that a copy would write over: a file left out on such a side under a name the
other side has, in any case (or under the same name with the hidden attribute
on Windows), is listed after all, with **Skip**.

A file on one side and a folder on the other under names that differ only in
case are a type mismatch like any other; the replacement takes the source's
spelling too.

Copying and deleting follow the same rules as in the panels, so a read-only
folder or an archive that cannot be changed is refused with the reason before
the job starts.

## Keys

| Key | What it does |
|---|---|
| **Alt+C**, **Enter** in a folder field | Compare |
| **Alt+Y** | Synchronize |
| **Ctrl+U** | Swap the folders |
| **Alt+L**, **Alt+R** | Go to the left, right folder field |
| **Alt+O**, **Alt+S**, **Alt+F** | Options, Show, filter by name |
| **Down** | From a folder or filter field into the list |
| **Ctrl+T** | Next action of the selected rows |
| **Ctrl+Right**, **Ctrl+Left**, **Ctrl+0** | Copy →, ← Copy, Skip |
| **Alt+Left**, **Alt+Right** | Delete left, delete right |
| **Ctrl+D** | Default action |
| **Ctrl+A**, **Ctrl+Shift+A**, **Ctrl+I**, **Space** | Select all, none, invert, toggle one row |
| **Menu**, **Shift+F10** | Context menu |
| **Esc** | Stop comparing, else clear the name filter, else leave |

All but Enter, Down, Space, the menu keys and Esc can be changed in the
keyboard shortcuts.

## Looking at the differences

Select a row that exists on both sides and press **Enter** (or double-click it, press **F3**, or use
**Compare side by side**) to open the side-by-side view of the two files.

- **Text files** are shown in two aligned panes with line numbers; changed
  blocks are coloured and the changed characters within a line are marked.
  The two panes scroll together.
- **Other files** (binary, or in another encoding) are shown as rows of hex
  bytes, with only the rows that differ; the **ASCII** button (Ctrl+H)
  switches to text.

| Button | Key | What it does |
|---|---|---|
| Change (arrow down), Change (arrow up) | **F7**, **Shift+F7** (also **Alt+Down**, **Alt+Up**) | Next, previous change |
| File (arrow right), File (arrow left) | **Alt+Page Down**, **Alt+Page Up** | Next, previous file with differences |
| Copy → | **Alt+Right** | Copy this change from the left file to the right |
| ← Copy | **Alt+Left** | Copy this change from the right file to the left |
| Undo | **Ctrl+Z** | Undo the last copied change |
| Save | **Ctrl+S** | Write the modified files |
| Back | **Esc** | Return to the list |

Copying a change edits the files only in memory until you press **Save**
(lcmd asks if you leave with unsaved changes). Saving does not work inside
archives and on some network locations; the view says which side is
read-only and why. Very large files are cut: a text file over 16 MiB is not
compared, a binary one is compared on its first 16 MiB, and at most 5000
differing rows are shown (the view says so).

You can use the same view without comparing whole folders: **Compare by
content** (Commands menu, context menu, command palette) compares two marked
files, or one file per panel, or the file under the cursor with the file of
the same name in the other panel.

For a quick look without opening the page, **Compare folders**
(**Shift+F2**) marks in both panels the entries that differ, so you can copy
them with F5 as usual. It looks at these two folders only, not into their
subfolders: when nothing differs, the message offers **Synchronize…**, which
compares everything below (see
[File tools](file-tools.md#comparing-folders-quickly)).

## Recipes

### Back up a folder to a USB drive

Goal: the drive holds a copy of `~/Documents` that is updated when you run
it, and never loses its older files by accident.

1. Plug in the drive. In the left panel open `~/Documents`, in the right
   panel the folder `Documents` on the drive (create it with **F7** the first
   time).
2. Press **Ctrl+Shift+Y**. Leave **Recursive** on and **Compare by** *Date and size*.
3. Press **Compare**. On the first run everything is "Only left" and will be
   copied to the right.
4. On later runs, files you deleted from `~/Documents` still exist on the
   drive and show as "Only right" with the action *← Copy*, which would bring
   them back. Right-click, **Select by status > Only right**, then choose
   **Skip (do nothing)** to keep them on the drive, or **Delete right** to
   remove them there (you will be asked to confirm).
5. If a file shows "Right newer" you changed the backup copy; decide per row.
6. Press **Synchronize**.

If the drive is formatted as FAT or exFAT, modification times are stored
with a 2-second resolution (and sometimes in a different time zone), which
can make every file look different. The default tolerance of 2 seconds covers
the resolution; if every file shows as changed, choose **Compare by** *Size*,
or *Content* for an exact check.

### Two-way sync of a project between two computers

Goal: you worked on a project on a laptop and on a desktop; bring both up to
date.

1. Open the project folder on one side and the copy (for example on a USB
   drive or a mounted share) on the other.
2. **Compare by** *Date and size*. The suggested actions are exactly a two-way
   sync: new files go to the side that lacks them, and of a file changed on both
   sides only the newer one is copied over the older one.
3. Rows marked **Different** (equal dates, other size) and
   **Type mismatch** are skipped. Open a *Different* row with **Enter**: look at
   the changes and copy them across by hand with **Alt+Right** and
   **Alt+Left**, then **Save**. Resolve a type mismatch with *Copy →* or *Copy ←*
   (replace, see above).
4. Press **Synchronize**, then **Compare** again; with the *Only different*
   filter the list should now be empty.

Two-way sync cannot tell that you *deleted* a file on one side (it looks
the same as a file that is new on the other), so deleted files come back.
Delete on both sides, or choose to delete the rows yourself.

### Make one folder an exact mirror of another

Goal: the right folder must contain exactly what the left folder contains.

1. Compare. Select the rows with **Select by status > Only right**, then set
   **Delete right**.
2. Select **Right newer** rows and set **Copy →** (the left side wins).
3. Check the summary line, press **Synchronize**, confirm the deletions.

### Check that a backup is intact

1. Compare the original and the backup with **Compare by** *Content*.
2. The list should be empty. Any row is a difference: open it with
   **Enter** to see where the files differ.

### See what changed between two versions

Open the old and the new copy of a folder on the two sides, **Compare by**
*Content*, set **Show** to *Changed* and step through the files with **Alt+Page
Down** in the compare view.
