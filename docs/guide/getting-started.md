# Getting started

This page is for your first hour with lcmd: the two panels, marking files, the
function keys, tabs, bookmarks and views. The details of every file operation
are in [Working with files](files.md).

- [The quick tour](#the-quick-tour)
- [The two panels](#the-two-panels)
- [Moving around](#moving-around)
- [Marking files](#marking-files)
- [The F-keys](#the-f-keys)
- [Copying, moving and deleting](#copying-moving-and-deleting)
- [The job queue](#the-job-queue)
- [Tabs](#tabs)
- [Several windows](#several-windows)
- [History and bookmarks](#history-and-bookmarks)
- [The command palette](#the-command-palette)
- [Views](#views)
- [Coming from Total Commander or Midnight Commander](#coming-from-total-commander-or-midnight-commander)

![The main window in the light style](../screenshots/main-light.png)

## The quick tour

The first time you start lcmd, a small card shows you the main things in five
steps: the two panels, copying and moving, Places, the menu and the command
palette, and where to find help. It names your shortcuts and frames what it
speaks of. **Next** goes on and **Back** returns; **Skip** or **Esc** leaves it
at any step, and it does not come back by itself. To see it again, choose
**Help > Quick tour** in the main menu, or "Quick tour" in the command palette.

The tour does not come when you start lcmd with a folder or file to open, or
when settings of an earlier use are there.

## The two panels

lcmd shows two folders side by side. One panel is **active**: it has the
cursor, and commands such as copy, delete or rename work on it. Copy and move
send files to the folder shown in the **other** panel. So open the source on one
side, the destination on the other, and press F5.

| Key | What it does |
|---|---|
| **Tab** | Switch to the other panel |
| **Ctrl+U** | Swap the two panels |
| **Ctrl+Shift+U** | Show the folder of the active panel in the other panel too (Target equals source). In a Disk usage panel it shows the folder of the item under the cursor |
| **Alt+Shift+F1**, **Alt+Shift+F2** | Show only the left or only the right panel; repeat to get both back |

The panels sit side by side in a wide window and one above the other in a
narrow one. Main menu > Configuration > Panel layout lets you choose.

## Moving around

| Key | What it does |
|---|---|
| **Up**, **Down**, **Page Up**, **Page Down**, **Home**, **End** | Move the cursor |
| **Enter** | Open a folder, an archive or a file ([how files open](files.md#opening-files-and-running-programs)) |
| **Backspace** | Go to the parent folder |
| **Alt+Left**, **Alt+Right** | Back and forward in the history of this panel; the clock button next to the path lists it |
| **Ctrl+L** | Edit the path: type a folder, a file or a remote address such as `sftp://server/home` ([the path bar](files.md#folders-and-paths)) |
| **Alt+F1**, **Alt+F2** | Places for the left or right panel: your folders, bookmarks, drives and network places (also **Ctrl+[** and **Ctrl+]**) |
| **Ctrl+\\** | Go to the root of the file system |
| **Shift+`** (that is `~`) | Go to your home folder |
| **Ctrl+R** | Reload the folder |
| Typing letters | Jump to the first name that matches; a new search after two seconds or in another folder |
| **Ctrl+S** | Quick filter: show only the names that match what you type |

Press **F9** (or the menu button) to open the main menu. It shows every command
with its key.

**Quick filter.** Press **Ctrl+S** again or **Esc** to close it. By default it
keeps the names that start with your text. Preferences > Panels and layout >
"Quick filter matching" can match the end, any part or a regular expression
instead. Case does not matter. An invalid regular expression is shown in the bar
and filters nothing. Each panel has its own quick filter, which stays when you
switch tabs and is cleared when you quit.

**When lcmd cannot show a folder.** If you have no permission to read it, the
panel says **Permission denied**; **Left** or **Backspace** goes back. See
[Administrator mode](files.md#folders-you-may-not-read-administrator-mode). If
the folder is deleted or renamed elsewhere, the panel goes to the nearest folder
above it that still exists and says so. If a folder takes long to read, **Esc**
leaves it.

## Marking files

Commands work on the **marked** files. With no marks they work on the file under
the cursor. Marked files are shown in the mark colour.

| Key | What it does |
|---|---|
| **Space** | Mark or unmark, move down, and show the size of a folder |
| **Insert** | Mark or unmark and move down |
| **Shift+Up**, **Shift+Down** | Mark while moving |
| **Shift+Home**, **Shift+End**, **Shift+Page Up**, **Shift+Page Down** | Mark from the cursor to there |
| **Ctrl+click**, **Shift+click** | Toggle a mark, or mark a range |
| **Ctrl+A**, **Ctrl+Shift+A** | Select all, clear all marks |
| **Keypad +**, **Keypad -** | Mark or unmark by a pattern |
| **Keypad \*** | Invert the marks |

The pattern is for example `*.jpg`. More patterns and the special cases are in
[Selecting and marking files](files.md#selecting-and-marking-files).

**Ctrl+F** *filters* the panel with the same kind of pattern: only matching names
stay visible until you clear the pattern.

## The F-keys

The bar at the bottom shows the function keys. Each one is also a button.

| Key | Command | What it does |
|---|---|---|
| **F1** | Help | Opens the [user guide](README.md) in your browser |
| **F2** | Rename | Edits the name in place (**Shift+F6** does the same) |
| **F3** | View | Shows the file in the [viewer](viewer.md); **Esc** returns |
| **F4** | Edit | Opens the file in your [text editor](files.md#creating-and-editing-files) |
| **F5** | Copy | Copies the marked files to the other panel's folder |
| **F6** | Move | Moves them there |
| **Shift+F5** | Copy here | Copies the marked files into the same folder under a new name |
| **F7** | New folder | Creates a folder; "a/b/c" creates nested ones |
| **F8** | Delete | Moves to the Trash, after asking; **Shift+Delete** deletes permanently |
| **F9** | Menu | Opens the main menu |

![The viewer (F3)](../screenshots/viewer.png)

The viewer shows text, hex, pictures, rendered Markdown and file metadata. If a
file on this computer changes while you look at it, it is shown again where you
were; at the end of a growing text file the view stays at the end. This does not
work for files on servers or inside archives.

## Copying, moving and deleting

**F5** and **F6** open a dialog. It has the destination (the other panel's
folder is filled in), what to do when a file already exists, and options such as
keeping permissions and times or verifying the copy.

![The copy dialog](../screenshots/copy-dialog.png)

If a name is already taken and you chose to be asked, lcmd shows both files. The
buttons are **Abort**, **Skip** and one that carries out what the list **Action**
says, for example **Overwrite**. Enter means **Skip**, so it never replaces
anything.

![The conflict dialog](../screenshots/conflict-dialog.png)

**F8** moves files to the Trash and asks first. Both are settings in
Preferences > General. **Ctrl+Z** takes back your last file operation.

More in [Working with files](files.md):
[copying and moving](files.md#copying-and-moving),
[existing files](files.md#when-a-file-already-exists),
[the trash](files.md#trash) and [Undo](files.md#undo).

## The job queue

Copy, move, delete, pack and unpack run as **jobs** in the background, so you
can keep working. A progress window has Pause, Cancel and Background. In the
copy dialog, **Queue** (F2) starts the job without that window. The **Jobs**
button in the header bar lists what is running or waiting. Jobs that touch the
same folders wait for each other. Preferences > File operations > "Parallel
operations" sets how many run at once.

If a job fails or skips something, **Details** on its notice lists every item
and why. **Show last problems** (Files menu or command palette) opens that list
again, for the last five such jobs. If a server or drive stops answering, the
window says that it is still waiting, and Cancel still works.

![The jobs list](../screenshots/jobs-popover.png)

## Tabs

Each panel has its own tabs, like a browser.

| Key | What it does |
|---|---|
| **Ctrl+T** | New tab |
| **Ctrl+W** | Close the tab |
| **Ctrl+Shift+T** | Reopen the tab you closed |
| **Ctrl+Tab**, **Ctrl+Shift+Tab** | Next, previous tab |
| **Ctrl+1** ... **Ctrl+9** | Go to a tab by number |
| **Ctrl+Shift+L** | Lock the tab (or unlock it) |
| **Alt+Shift+L** | Lock the tab but allow folder changes (or unlock it) |
| **Ctrl+Shift+N**, **Alt+Shift+N** | Move the tab to a new window, to the next window |

A **locked** tab keeps its folder. When you open a folder, go up or back, or
jump to a bookmark or a typed path, it opens in a new tab next to the locked one.
A tab locked with "allow folder changes" can move, but returns to its own folder
when you switch to it again. A padlock shows the lock (closed: stays; open: may
change folders). **Ctrl+W** does not close a locked tab. The tab's context menu
(right click) has the same commands. The only tab of a panel cannot move to a
new window, which would show the same; **Ctrl+N** opens a second window.

Tabs, histories and positions are restored when you start lcmd again.

## Several windows

**Ctrl+N** (Commands > New window) opens another window with its own two panels
and tabs, starting in the folders you are looking at. The windows share your
settings, bookmarks, histories and jobs. F5 and F6 work between the two panels of
one window; to copy between windows, drag files from one to the other. Drag a
tab onto another window's tab bar to move it there, or drop it outside every
window to get a new one.

**Quit** at the end of the main menu (**Ctrl+Shift+Q**, "Quit lcmd" in the
command palette) closes all windows. See
[Windows and the saved session](files.md#windows-and-the-saved-session) for what
comes back at the next start.

## History and bookmarks

- **Alt+Left** and **Alt+Right** walk through the folders you visited.
- **Ctrl+Shift+D** adds the current folder to your bookmarks.
- **Ctrl+D** opens Places for the active panel, with your bookmarks. So do
  **Alt+F1** and **Alt+F2** for the left and right panel.
- Bookmarks are edited in Preferences > Places. Remote locations can be
  bookmarked too, and saved as [network places](network.md).

![Places](../screenshots/places.png)

## The command palette

**Ctrl+Shift+P** opens the command palette. Type a few letters of any command
("multi", "sync", "hidden") and press Enter. Recently used commands come first.
Commands that cannot run right now are greyed out. It is the quickest way to
find a command whose key you do not remember, and to run commands that have no
key by default (for example "Compare by content").

![The command palette](../screenshots/command-palette.png)

## Views

Each panel can show its files differently. Pick a view from the view button in
the toolbar, from the Left or Right menu, or with its key.

| View | Key | Good for |
|---|---|---|
| Full | **Ctrl+F2** | Name, extension, size, date and attributes in columns |
| Brief | **Ctrl+F1** | Many names at once in several columns |
| Thumbnails | **Ctrl+Shift+F2** | Pictures |
| Miller columns | **Ctrl+Shift+F3** | Parent folder, current folder and a preview side by side |

![Brief view](../screenshots/view-brief.png)

![Thumbnails view](../screenshots/view-thumbnails.png)

![Miller columns](../screenshots/view-miller.png)

| Key | What it does |
|---|---|
| **Ctrl+F3**, **Ctrl+F4**, **Ctrl+F5**, **Ctrl+F6** | Sort by name, extension, size, date; press again to reverse |
| **Ctrl+H** | Show or hide hidden files (not shown at first; [more](files.md#views-in-detail)) |
| **Ctrl+Q** | Quick view: a panel shows the file under the cursor of the other panel |
| **Ctrl+B** | Branch view: all files below this folder in one list; press again to leave |

KDE Plasma uses **Ctrl+F1** to **Ctrl+F4** for its virtual desktops: click the
column headers there, or choose other keys in Preferences > Keyboard.

More about [each view](files.md#views-in-detail) and about
[your own views and columns](customization.md#views-and-columns).

## Coming from Total Commander or Midnight Commander

Most keys are the ones you know. Differences are in the last column.

| You want to | Total Commander | Midnight Commander | lcmd | Note |
|---|---|---|---|---|
| Switch panel | Tab | Tab | **Tab** | |
| View a file | F3 | F3 | **F3** | |
| Edit a file | F4 | F4 | **F4** | opens your text editor |
| Copy | F5 | F5 | **F5** | |
| Move | F6 | F6 | **F6** | |
| Copy in the same folder | | | **Shift+F5** | asks for the new name |
| New folder | F7 | F7 | **F7** | |
| Delete | F8 / Del | F8 | **F8** / Delete | goes to the Trash by default |
| Menu | F9 | F9 | **F9** | |
| Rename in place | Shift+F6 | | **F2** (Shift+F6 also works) | |
| Mark file | Insert / Space | Insert | **Insert**, **Space** | |
| Mark by mask | Num + | + | **Keypad +** | |
| Unmark by mask | Num - | \ | **Keypad -** | |
| Invert marks | Num * | * | **Keypad \*** | |
| Compare folders | Shift+F2 | | **Shift+F2** | marks the differences in both panels |
| Search files | Alt+F7 | Alt+? | **Alt+F7** (also **Ctrl+Shift+F**) | [Search](search.md) |
| Synchronize folders | menu Commands | | **Ctrl+Shift+Y** | [Synchronize](synchronize.md) |
| Multi-rename | Ctrl+M | | **Ctrl+M** | [Multi-rename](file-tools.md#multi-rename) |
| Undo | | | **Ctrl+Z** | [Undo](files.md#undo) |
| Pack files | Alt+F5 | | **Alt+F5** (also **Alt+Shift+F5**) | [Archives](archives.md) |
| Unpack files | Alt+F9 | | **Alt+F9** (also **Ctrl+Shift+F9**) | |
| Folder sizes | Alt+Shift+Enter | | **Alt+Shift+Return** | |
| Disk usage | | | **Alt+Shift+F7** | biggest items of a folder |
| Properties | Alt+Enter | | **Alt+Return** | |
| Swap panels | Ctrl+U | Ctrl+U | **Ctrl+U** | |
| Go to the command line | typing | typing | **Ctrl+E** | [Terminal](terminal.md) |
| Show the shell | | Ctrl+O | **Ctrl+O** | a full-size terminal |
| Parent folder | Backspace | | **Backspace** | |
| Folder history | Alt+Left / Right | Alt+H | **Alt+Left** / **Alt+Right** | |
| Bookmarks | Ctrl+D | Ctrl+\\ | **Ctrl+Shift+D** (add), **Ctrl+D** (list, active panel), **Alt+F1** (list) | |
| Filter the panel by a mask | | | **Ctrl+F** | |
| Quick filter | Ctrl+S | Ctrl+S | **Ctrl+S** | |
| Quick view | Ctrl+Q | Ctrl+X Q | **Ctrl+Q** | |
| Branch view | Ctrl+B | | **Ctrl+B** | |
| Hidden files | | Alt+. | **Ctrl+H** | |
| Open an archive | Enter / Ctrl+PgDn | Enter | **Enter** / **Ctrl+Page Down** | **Ctrl+Page Up** leaves; e-mail messages open with **Ctrl+Page Down** only |
| Connect to FTP | Ctrl+N | | **Network** menu | [Network](network.md) (**Ctrl+N** in lcmd opens a new window) |

Every key can be changed in Preferences > Keyboard (see
[Keyboard shortcuts](customization.md#keyboard-shortcuts)). Some desktops take
Alt+F1, Alt+F2, Alt+F5, Alt+F7 and Alt+F9 before lcmd sees them. So Places,
Pack, Search and Unpack have a second key: **Ctrl+[** and **Ctrl+]**,
**Alt+Shift+F5**, **Ctrl+Shift+F** and **Ctrl+Shift+F9**.
Menus and the button bar show the first key. A keymap you changed keeps only the
keys you chose.

## Where to go next

- [Working with files](files.md): everything about copying, deleting, opening
  and properties.
- [Search files](search.md) when you cannot find something.
- [Synchronize folders](synchronize.md) to compare and update two folders.
- [Multi-rename](../MULTI_RENAME.md) to rename a whole selection.
- [Customizing lcmd](customization.md) to make it yours.
