# Searching for files

**Search files** (**Alt+F7**, or **Ctrl+Shift+F** on desktops that keep Alt+F7
for themselves; also in the Commands menu and the command palette) finds files
and folders by name, by what they contain, by size, by date and by
attributes. It searches below a folder, in the background, and shows hits as
they are found.

![The search page](../screenshots/search.png)

The search opens inside the main window by default. Preferences > Windows >
"Open the search (Alt+F7)" lets it open in a window of its own instead. The
fields are the same.

## The search bar

The top of the window is the search bar: the **file name** and the **text** to look
for on the first line, the **folder** and the **Filters** button on the second. The
results fill the rest of the window. **Enter** in any field starts the search (also
while one runs: it starts again with what you typed); **Esc** stops a running
search and, when nothing runs, closes the page.

| Field | What to enter |
|---|---|
| **File name** | A mask such as `*.pdf` (the box next to it switches between *Glob* and *Regular expression*). Leave it empty to match every name. The clock button lists the 12 most recent name patterns. |
| **Containing text** | Text to look for inside files (the box next to it: *Text*, *Regular expression*, *Hex bytes*). Leave it empty to search by name only. |
| **Folder** | The folder to search. It starts as the folder of the active panel; the folder button opens a picker. |

The last options you used are restored the next time. Search covers local
folders. It does not search network places; to look through a remote server, copy
what you need to a local folder first.

### Filters

The **Filters** button (**Alt+F**) opens a panel with the other options:

| Field | What to enter |
|---|---|
| **Find** | *Files and folders* (default), *Files only* or *Folders only*. Symbolic links count as files. |
| **Match case** | Applies to the file name, the excluded names and the text. Off by default: `readme` finds `README`. |
| **Whole words only** | For text search: `done` does not match `undone`. |
| **Text encoding** | *Automatic* (detects UTF-8 and UTF-16 with a byte-order mark, and guesses others), *UTF-8*, *UTF-16 LE*, *UTF-16 BE*. |
| **Exclude names** | Masks of names to skip, separated by `;`. An excluded folder is not entered at all. |
| **Comment contains** | Only entries whose file comment contains the text. |
| **Minimum size**, **Maximum size** | Whole numbers of **bytes**, both inclusive. 10 MiB is `10485760`; 1 MB is `1000000`. |
| **Modified on or after**, **Modified on or before** | Dates as `YYYY-MM-DD`, both inclusive (the "before" date covers the whole day; dates are read as UTC). |
| **Hidden**, **Read-only** | *Any*, *Yes* or *No*. Hidden means the entry's own name starts with a dot (or it has the hidden attribute on Windows); a normal file inside a hidden folder is not hidden itself. |
| **Additional folders** | More folders, separated by `;` |
| **Maximum depth** | Empty for no limit. `1` looks only at the direct contents of the folder, `2` one level deeper, and so on. |
| **Follow symbolic links** | Off by default, so links are listed but never entered (this also keeps loops from happening). |
| **Stay on this file system** | Off by default. When on, folders on another drive or mounted location (another disk, a network mount, `/proc`, a USB stick) are not entered, like `find -xdev`. The mount point folder itself is still listed if it matches; only its content is skipped. With several folders, each one counts its own file system. On Windows only other drives and shares are told apart, not folders mounted inside a drive. |
| **Search inside archives** | Also looks inside ZIP, TAR, 7z and RAR files that it meets (see below). |

Every filter that is not at its default shows as a **chip** under the search bar
("Files only", "Size at least 2.00 KiB"). Click the x on a chip to put that
filter back. Enter in a field of the panel starts the search and closes the panel;
**Esc** closes it.

A mistake in a field (a broken regular expression, a date such as `2024-02-30`,
a minimum above the maximum) is shown under the bar and the search does not
start until it is fixed.

## Name masks and regular expressions

**Glob** (the default) uses the same masks as marking and filtering:

| Mask | Matches |
|---|---|
| `*.pdf` | every name ending in `.pdf` |
| `*.rs;*.toml` | several masks, separated by `;` |
| `report?.txt` | `report1.txt`, not `report10.txt` |
| `IMG_[0-9][0-9][0-9][0-9].jpg` | `IMG_` and four digits |
| `[!.]*` | names that do not start with a dot |
| `*.log;\|debug*` | all `.log` files except those starting with `debug` (a leading `\|` excludes; type the bar without the backslash) |
| `report` | only a file called exactly `report`; a mask must match the whole name |

A mask is matched against the **name** only, not the path.

**Regular expression** mode takes one expression ([Rust syntax](https://docs.rs/regex/latest/regex/#syntax))
that may match **anywhere** in the name. Use `^` and `$` to pin it to the
start and the end:

| Expression | Matches |
|---|---|
| `todo` | any name that contains `todo` (`todo.txt`, `my_todo_list.md`) |
| `^IMG_\d{4}\.(jpg\|jpeg)$` | `IMG_0412.jpg`, `IMG_0413.jpeg` but not `IMG_0412.png` |
| `\.(tar\.gz\|tgz)$` | names ending in `.tar.gz` or `.tgz` |
| `^(main\|lib)\.rs$` | `main.rs` and `lib.rs` only |

(In a Markdown table `|` has to be escaped, so `\|` above is the plain `|` you
type.)

Without **Match case** both modes ignore case.

## Searching for text

Type the text into **Containing text**. Only files are checked (a folder
cannot contain text). Files are read as they are, so text is found in any
kind of file, not only in plain text files.

- **Text** finds the characters you typed, literally. `a.b` finds `a.b`, not
  `axb`.
- **Regular expression** finds a pattern: `TODO:\s+\w+` finds `TODO: fix` but
  not `TODO:`. The whole file is examined as one text, up to 256 KiB per
  file; for a larger file the search cannot decide and counts it as an issue
  (see below) instead of a hit.
- **Hex bytes** finds bytes: pairs of hex digits separated by spaces, such as
  `CA FE BA BE` (it finds Java class files) or `25 50 44 46` (the start of
  a PDF, `%PDF`). Case does not matter.
- **Whole words only** (under Filters) turns `done` into a word: it matches
  `done.` and `(done)` but not `undone` or `abandoned`.
- **Text encoding** matters for files saved as UTF-16 (common for Windows
  exports): *Automatic* recognises them by their byte-order mark; choose
  *UTF-16 LE* when a file has none and nothing is found.

A name pattern and a text can be combined: only files whose name matches *and*
that contain the text are listed.

## Searching in archives

Switch on **Search inside archives** in the Filters. When the
search meets a ZIP, TAR, compressed TAR, 7z or RAR file it also searches the
files inside it, with the same name, size, date and text conditions. It also looks into
[e-mail messages](archives.md#e-mail-messages) and
[mailboxes](archives.md#mailboxes-in-one-file). Hits are
shown as `archive.zip!folder/file.txt` and can be viewed (F3) and copied out
like any other result.

7z and RAR archives need the 7-Zip or unrar program installed (see
[Archives](archives.md)); archives that cannot be read are counted as issues and skipped. Searching inside archives is slower, because every
archive has to be read.

## Working with the results

Hits appear in the list while the search runs. A line above the list shows the
folder being searched; the status line below it counts the results, the entries
scanned and the time. Things that could not be read (a folder without permission,
an archive that cannot be opened, a regular expression applied to a file that is
too large) are counted as "issues" there, with the last one named. When nothing is
found, the list area says so (and, if there were issues, which).

The list has the columns *Name* (with the file icon), *Folder* (relative to the
folder searched; the tooltip shows the full path), *Size* and *Modified*. For a
text search a *Match* column shows the first line that contains the text, with the
match in bold. Click a column header to sort.

### Keyboard

Everything can be done without the mouse. The focus starts in the file name.

| Key | What it does |
|---|---|
| **Enter** in a field | Starts (or restarts) the search |
| **Esc** | Stops a running search; then clears the filter of the results; then closes the search |
| **Down** in a field | Moves into the results |
| **Alt+N**, **Alt+T**, **Alt+D** | Back to the file name, the text, the folder |
| **Alt+F** | Opens the filters |
| **Enter** on a result | Goes to the file: closes the search, opens its folder in the active panel and puts the cursor on it |
| **F3**, **F4** | Views, edits the result |
| **Shift+F10**, **Menu** | Opens the context menu of the results (also the right mouse button) |
| Typing in the list, or **Alt+R** | Filters the results by name and folder; Esc clears the filter |

The keys of the search window are commands in the shortcuts dialog (category
"Search and compare") and can be changed there.

The context menu and the buttons under the list offer:

| Item | What it does |
|---|---|
| **Go to file** | Closes the search, opens the folder of the file in the active panel and puts the cursor on it |
| **View**, **Edit** | Shows the file in the viewer; Esc returns to the results. Opens it in your editor |
| **Copy path** | Puts the full path of the selected results on the clipboard, one per line |
| **Show selected in panel** | Lists the selected results in the active panel |
| **Show in panel** (button), **Show all in panel** (menu) | Lists all results in the active panel |

**Show in panel** turns the panel into a list of the results. A chip at the top
reads "Search results: *.pdf" (and "· contains text" for a text search). Each
row shows where the item is (its path below the searched folder, or the whole
path when you searched several), and the cursor is on the result you had
selected. **Ctrl+Z** after a delete or move brings the row back. In
that list everything works as in a normal folder: mark files, press **F5** to
copy them to the other panel, **F6** to move, **F8** to delete, **Ctrl+M** to
rename them, **F3** to view. Click the chip to reopen the search with the same
options, and **Esc** or the x on the chip to go back to the folder you came
from. A filter on top of the results (**Ctrl+S**, **Ctrl+F**) narrows the list
further.

## Recipes

Each recipe lists only the fields that need to be filled in; leave the others
at their defaults.

**1. PDFs over 10 MB changed this year**

| Field | Value |
|---|---|
| File name | `*.pdf` |
| Minimum size | `10485760` |
| Modified on or after | `2026-01-01` (put the first day of the year here) |
| Find | Files only |

**2. Files containing TODO, but not in `target/` or `.git/`**

| Field | Value |
|---|---|
| Containing text | `TODO` |
| Match case | on (so `todo` in prose is ignored) |
| Find | Files only |
| Exclude names | `target;.git` |

An excluded folder is skipped completely, so this is also much faster than
searching everything and ignoring the hits.

**3. All source files of two kinds**

| Field | Value |
|---|---|
| File name | `*.rs;*.toml` |
| Find | Files only |

**4. Camera pictures by number**

| Field | Value |
|---|---|
| File name | `^IMG_\d{4}\.(jpe?g)$`, with the box set to *Regular expression* |

Finds `IMG_0412.jpg` and `IMG_0413.JPEG` (case is ignored), not `IMG_12.jpg`.

**5. The word "done", not "undone"**

| Field | Value |
|---|---|
| Containing text | `done` |
| Whole words only | on |

**6. Files modified in the last days**

| Field | Value |
|---|---|
| Modified on or after | the date a few days ago, for example `2026-12-03` |
| Find | Files only |

There is no "last 7 days" field; type the date. Sort the panel by date after
**Show in panel** to see the newest first.

**7. Empty files**

| Field | Value |
|---|---|
| Maximum size | `0` |
| Find | Files only |

**8. Hidden files and folders in a folder, one level deep**

| Field | Value |
|---|---|
| Hidden | Yes |
| Maximum depth | `1` |

Lists `.config`, `.cache` and similar entries directly in the folder.

**9. PDFs that have the wrong extension**

| Field | Value |
|---|---|
| Containing text | `25 50 44 46`, with the box set to *Hex bytes* |
| Exclude names | `*.pdf` |
| Find | Files only |

Every file that contains the `%PDF` bytes but is not called `.pdf`. Reading
every file takes time on a big folder; narrow it with a maximum size or a
date.

**10. A phrase in log files inside zip archives**

| Field | Value |
|---|---|
| File name | `*.log` |
| Containing text | `connection refused` |
| Search inside archives | on |

**11. Remove temporary files**

| Field | Value |
|---|---|
| File name | `*.tmp;*.bak;~*` |
| Find | Files only |

Press **Search**, **Show in panel**, **Ctrl+A** to mark everything, then **F8**
to move the files to the Trash. Check the list before you press F8.

**12. Folders called `node_modules`**

| Field | Value |
|---|---|
| File name | `node_modules` |
| Find | Folders only |

## Things search does not do

- It does not search network places or cloud storage: every folder you search
  from has to be a local folder.
- It has no "saved searches": the last options and the 12 most recent name
  patterns are remembered, and masks you use for marking can be saved under a
  name in the pattern dialog (Preferences > Panels and layout > "Saved
  patterns").
- It does not evaluate expressions; the name and size filters above are all
  there is. To select by a calculated condition, use a [custom
  column](customization.md#custom-columns) and sort by it.
