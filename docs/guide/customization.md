# Customizing lcmd

Almost everything in lcmd can be changed, from the keys to the columns. This
page covers Preferences, shortcuts and buttons, views, looks, your own
commands, languages and the configuration files.

- [Preferences](#preferences)
- [Removing an entry and Undo](#removing-an-entry-and-undo)
- [Keyboard shortcuts](#keyboard-shortcuts)
- [The toolbar and the function-key bar](#the-toolbar-and-the-function-key-bar)
- [Views and columns](#views-and-columns)
- [Custom columns](#custom-columns)
- [Icon themes and accent colour](#icon-themes-and-accent-colour)
- [Fonts, density and colour scheme](#fonts-density-and-colour-scheme)
- [Colour rules](#colour-rules)
- [Order of names](#order-of-names)
- [User commands](#user-commands)
- [Languages](#languages)
- [Desktop environments](#desktop-environments)
- [The configuration files](#the-configuration-files)

## Preferences

To open **Preferences**, press **Ctrl+,**, or choose main menu (**F9**) >
Configuration > Preferences, or type "preferences" in the command palette
(**Ctrl+Shift+P**). Changes apply at once and are saved automatically. A few
advanced things can also be written by hand in
[the configuration files](#the-configuration-files).

![Preferences](../screenshots/preferences.png)

| Page | What you find there |
|---|---|
| **General** | Language, whether to confirm deletion and use the Trash, the parent-folder row, size units, date format, external editor command, file associations, running programs, notifications, and on Windows [the check for updates](installing.md#news-of-updates-on-windows) |
| **Appearance** | [Skin](skins.md), colour rules, fonts, colour scheme, accent colour, file and interface icon themes, layout and row density, icon size, mark colour, hidden files, and which parts of the window are shown (toolbar, function-key bar, command line, status bars, tab bars) |
| **Panels and layout** | Saved patterns, what the Space key does, quick filter matching, what a right click opens (Windows), how file extensions are shown, how names are sorted, panel orientation, visible panels, views and columns, custom columns |
| **Places** | Your bookmarks |
| **Toolbar and buttons** | The toolbar buttons |
| **User commands** | [Your own commands](#user-commands) |
| **Keyboard** | The shortcut of every command |
| **File operations** | Whether to confirm copying and moving, what to do when files conflict, copy buffer, parallel operations, verify after copy, fast native copy, [file comments](files.md#file-comments) |
| **Archives** | Archive support on or off, preview size |
| **Windows** | Whether the viewer, search, Multi-rename, Synchronize and Preferences open inside the main window or in a window of their own (Preferences has none of its own: it is then a dialog over the main window); viewer line wrapping |
| **Network** | Connection timeout, where passwords are saved, built-in clients where GVfs offers a choice (see [Network places](network.md)) |
| **Terminal** | Shell, whether the terminal follows the active folder, focus after commands (see [Command line and terminal](terminal.md)) |
| **Plugins** | Turning [plugins](plugins.md) on and off, and their [settings](plugins.md#settings-of-a-plugin) |

Some settings in more detail:

- **Size units**: automatic binary (`1.43 MiB`), automatic decimal (`1.50 MB`),
  bytes, or always KiB, MiB or GiB.
- **Date format**: a pattern such as `%Y-%m-%d %H:%M` (the default),
  `%d.%m.%Y %H:%M` or `%d %b %Y`. The codes are listed under
  [Time patterns](../SCRIPTING.md#time-patterns).
- **External editor command**: what **F4** runs. `%f` or `{}` stands for the
  file: `code %f`, `kate {}`. Empty means the default text editor of your
  desktop.
- **Space key**: *Mark and size* (the default) marks the file and shows the size
  of a folder; *Size only* does not mark.
- **File extension**: *In the Name column* (the default) or *Separate column*
  (the name without its extension, and an Ext column, as in Total Commander).

### What Enter does with a file

- **File associations** (General): a name mask and a command, for example `*.md`
  and `typora %f`. **Enter** uses them before the desktop's default application,
  and after a launch rule with **Open with…**.
- **Run programs with Enter** and **Launch rules** (General): Enter runs
  scripts, binaries and AppImages (on Windows also `.exe`, `.bat`, `.ps1` and
  `.msi`) instead of opening them as documents. Each rule has a kind of file, an
  optional name mask and an action: run in a terminal window, run in the
  background, ask, open as a document, or open with… The first matching rule
  wins; the defaults are listed in
  [Running programs](files.md#running-programs). A document that only has the
  execute bit is never run. **Shift+Enter** opens a program as a document.
- **To open a type of file with a program you choose**, add a launch rule, set
  its kind to **Any file**, type a mask such as `*.log` and pick the action
  **Open with…**. The list of installed applications opens, or type a command.
  Folders, and archives that Enter browses, are not affected.

## Removing an entry and Undo

Removing an entry of lcmd's settings does not ask: the entry goes at once, and a
notice names it and offers **Undo** for about ten seconds. This covers
bookmarks, colour rules, launch rules, saved patterns, toolbar buttons, the
shortcuts of a command, your own commands, custom views and columns,
Multi-rename presets and scripts, and network locations without a saved
password.

- **Undo** puts the entry back in its old place, with its shortcut and with
  what else the removal changed. Changes you made since then stay. If the name
  or the shortcut has been taken meanwhile, the entry comes back and lcmd says
  what differs.
- **Ctrl+Z** does the same, for whatever came last: a file you renamed, moved
  or copied after the removal is undone first, and the next **Ctrl+Z** brings
  the entry back. The button of the notice always brings back the entry it
  names.
- After several removals the notices follow each other, the newest first; each
  names the entry it brings back.
- Closing Preferences, a dialog or Places within the time moves the notice to
  the window.

Removing that cannot be taken back still asks, or does what it did before: a
network location with a saved password, a skin, and everything that deletes
files.

## Keyboard shortcuts

**Help > Keyboard shortcuts** (**Ctrl+?**) lists every shortcut by category. To
change one, open Preferences > Keyboard:

- **Change shortcut**: press the new key combination.
- **Add another shortcut** gives the command a second key.
- **Remove shortcuts** and **Reset to default** do what they say.
- A key that another command already uses is refused, and the dialog names that
  command.

Every command can have a key, also those without one by default, for example
"Compare by content", "Undo last multi-rename" or "Create checksum file…". If
you do not remember where a command is in the menus, the command palette finds
it by name.

In the configuration file the keys are stored by command name, in GTK notation
(`<Control>`, `<Shift>`, `<Alt>`, then the key):

```toml
[keymap.bindings]
"file.search" = ["<Alt>F3"]
"file.synchronize" = ["<Control><Alt>s", "<Control><Shift>y"]
```

Some default shortcuts are also used by desktops: Alt+F1 and Alt+F2 open the
launcher or run dialog, Alt+F7 and Alt+F9 move and minimise windows in GNOME,
and Ctrl+F1 to Ctrl+F4 switch virtual desktops in KDE Plasma. GNOME also takes
Alt+F5, which restores a maximized window: pack with Alt+Shift+F5 there, or with
**Files > Pack archive**. If your desktop takes a key first, choose another one
in lcmd.

## The toolbar and the function-key bar

**Toolbar.** At first it has Back, Forward, Up, Home, Reload, New tab, the view
menu, Quick filter (the funnel) and Search files (the magnifier). Preferences >
Toolbar and buttons shows the toolbar buttons in order, and below them all other
commands. A toolbar saved earlier stays as it is; **Restore default buttons**
gives it the buttons of today.

- Add a command with its **Add to toolbar** button, or remove one.
- To reorder, drag a row, or use **Alt+Up** and **Alt+Down**.
- **Restore default buttons** starts over.
- Show > Toolbar hides the toolbar.

**Function-key bar.** You do not edit the row of F1 to F9 buttons at the bottom
directly. Each button shows the command that has that plain F-key. Change the key
in Preferences > Keyboard and the bar follows. For example, remove **F2** from
"Rename" and give it to "Pack archive": the bar then shows "F2 Pack". Show >
Function-key bar hides the bar.

## Views and columns

A panel shows files in a **view**: Full, Brief, Thumbnails, Miller columns, or
your own custom views (for the keys see
[Getting started](getting-started.md#views)). Preferences > Panels and layout >
"View modes" lists the views and their columns. There you can:

- **Add column…**: choose from the columns the view does not show yet. Type to
  search, press Enter to add the first match, or pick rows; you can add several
  before you close the dialog. A new column goes to the end of the list;
- remove an added column with the trash button in its row. It keeps its width
  for when you add it again;
- hide Ext, Size, Date or Attr with their check boxes;
- reorder them (drag a row, or use its up and down buttons);
- set their width (0 is automatic). Widths you set by dragging a column header
  are remembered;
- **Add custom view mode**. Select your view to rename it (press Enter to apply)
  or remove it with the trash button. Panels and tabs that used a removed view go
  back to Full ([Undo](#removing-an-entry-and-undo) brings them back to it).

The **Left** and **Right** menus list your custom views by name.
**Ctrl+Shift+F1** switches to the first one, and then to the next.

Every view lists `name`, `ext`, `size`, `modified` and `attrs`. You can add
`git` (Git status), `comment`, `owner` (the user who owns the file), **Sender**,
**Subject** and **Message date** of
[e-mail messages](archives.md#e-mail-messages) (`custom:mail:sender`,
`custom:mail:subject`, `custom:mail:date`) and your
[custom columns](#custom-columns).

### Narrow panels

In a narrow panel the other columns make room for the names. First, columns with
automatic width shrink to their content. Then columns disappear one by one:
custom columns, Comment, Owner, Attr, Git, Date, Deleted, Ext, Size, and last
Original location in the trash and the columns of e-mail messages. They come back when there is room. A width you
set yourself is kept, and Name is never hidden.

To decide this by width, give a column a number in **Hide below**: the column is
shown only while its panel is at least that many pixels wide. For example, 700
for Owner keeps it in a full-screen window and drops it when the window takes
half of the screen. 0 means the column disappears only when names need its room;
among columns that make room, those with the higher number go first.

In the list of a view, a column that no panel showing the view has room for now
says "Not visible now: the panel is too narrow."

The settings page shows how wide your panels are now. The width of the panel
counts, so the divider and "show one panel only" matter too. These are logical
pixels, like column widths: on a scaled display one is more than one screen
pixel. Larger fonts do not change the number, so raise it if you enlarge the
text. A hidden column keeps its width and sorting.

## Custom columns

A custom column shows the result of a **template** for each file. A template is
text with `{ expression }` parts, such as `{name} ({fmt_size(size)})`.

To make one, open **Preferences > Panels and layout > Custom columns > New
custom column…**:

1. Type a title and choose the alignment, or pick a ready-made template.
2. Write the template. Inside `{ }` lcmd colours it and completes names while you
   type; **Ctrl+Space** shows everything: variables such as `size`, functions
   such as `fmt_size`, and file properties such as `entry["unix.mode"]`, each
   with its value for the file under the cursor.
3. Check the preview, which shows the file under the cursor and its neighbours. A
   column whose preview fails cannot be saved.
4. Choose the views under "Show in views" (the view of the active panel is
   offered) and press **Add**.

The list also lets you edit, duplicate and remove columns. Removing a column
takes it out of every view; [Undo](#removing-an-entry-and-undo) puts it back
into the views it was in. Changes apply at once, in all windows.

Click a column header to sort. A template that is a single `{…}` sorts by value
(numbers as numbers, times by time); other templates sort as text. If a template
fails for a file, its cell is empty. A template that does not compile leaves the
column empty and shows the error as a tooltip on the header. Times are shown in
local time.

| Template | Result for `report.final.pdf`, 1 500 000 bytes, modified 2023-11-14 |
|---|---|
| `{fmt_size(size)}` | `1.43 MiB` |
| `{format(modified, "%d.%m.%Y")}` | `14.11.2023` |
| `{ext.to_upper()}` | `PDF` |
| `{entry["unix.uid"]}:{entry["unix.gid"]}` | the owner and group numbers, such as `1000:100` |
| `{mode_string(entry["unix.mode"])}` | `-rw-r--r--` |
| `{if size > 1048576 { "large" } else { "small" }}` | `large` |
| `{switch ext { "pdf" => "document", "jpg" => "picture", _ => "other" }}` | `document` |

Templates use the [Rhai](https://rhai.rs/book/) language. They run in a sandbox:
no file, network or process access, and limited run time. All variables and
functions are in [Expressions and templates](../SCRIPTING.md), with many more
examples in its [Cookbook](../SCRIPTING.md#cookbook). Plugins can add
[fields](plugins.md#fields-of-files).

### Columns in the configuration file

You can also write columns by hand in `settings.toml`. A view names a column by
its id with the prefix `custom:`.

```toml
[[custom_columns]]
id = "kib"                              # letters, digits, "-", "_", "."
title = "KiB"                           # the column header (default: the id)
template = '{size / 1024}'
align = "end"                           # right-aligned, for numbers

[[view_modes]]
id = "custom"
name = "With KiB"
kind = "columns"
columns = [
  { id = "name" },
  { id = "custom:kib", width = 80 },    # width 0: automatic
  { id = "modified" },
]
```

Another example, a column with Unix permissions in the Full view:

```toml
[[custom_columns]]
id = "mode"                    # unique: letters, digits, "-", "_", "."
title = "Mode"                 # header text (default: the id)
template = '{mode_string(entry["unix.mode"])}'
align = "start"                # or "end", for numbers

[[view_modes]]
id = "full"
name = "Full"
kind = "columns"
columns = [
  { id = "name", width = 240 },
  { id = "size", width = 120 },
  { id = "modified", width = 160, hide_below = 600 },
  { id = "custom:mode", width = 90 },    # width 0 or missing: automatic
  { id = "ext", visible = false },
]
```

Columns appear in this order. Columns that are left out, or have
`visible = false`, are hidden; Preferences does not list a hidden column, apart
from `name`, `ext`, `size`, `modified` and `attrs`. A width of `0` is automatic. `hide_below` shows
the column only while its panel is at least that wide (`0`, the default, sets no
such limit; see [Narrow panels](#narrow-panels)). The Name column is never
hidden. The ids are `name`, `ext`, `size`, `modified`, `attrs`, `git`,
`comment`, `owner`, the three columns of e-mail messages above and `custom:<id>`
for a custom column.

A definition with an invalid or repeated id is ignored (Preferences says why).
Keys lcmd does not know are kept. Restart lcmd after editing the file.

## Icon themes and accent colour

Preferences > Appearance lets lcmd look different from the desktop, for example
when its one-colour icons are hard to read on a dark scheme. A
[skin](skins.md) sets many of these at once. The settings below say **From the
skin** by default, and any other value wins over the skin.

- **File icons**: the icon theme of files and folders in panels, the properties
  dialog and other file lists. *Follow system* uses the desktop's theme, or pick
  any installed theme that has file type icons. Icons the theme lacks come from
  the system theme. On Windows, **Use Windows file icons** (on by default) shows
  the icons of Windows Explorer instead, including the own icons of programs,
  shortcuts and `.ico` files; turn it off to use a theme.
- **Interface icons**: the theme of the symbolic icons of the toolbar, menus and
  buttons. While you choose a theme here, changes of the desktop's icon theme do
  not reach lcmd until you pick *Follow system* again.
- **Accent color**: the highlight colour of buttons, selections and focus: blue,
  teal, green, yellow, orange, red, pink, purple or slate.
- **Color scheme**: *From the skin*, *Follow system*, *Light* or *Dark*.

Themes are found in the icon folders of the system and your account
(`~/.local/share/icons`, `/usr/share/icons`, the Flatpak runtime's icons). Icon
theme choices are saved in `desktop.toml`, the accent colour in `settings.toml`.

![Appearance preferences, light](../screenshots/preferences-appearance.png)
![Appearance preferences, dark](../screenshots/preferences-appearance-dark.png)
![Panels with a colourful file icon theme, light](../screenshots/icon-theme-light.png)
![Panels with a colourful file icon theme, dark](../screenshots/icon-theme-dark.png)

## Fonts, density and colour scheme

Preferences > Appearance > Fonts sets four fonts, each with **Choose…** and
**Reset**: file list, viewer, terminal and command line, and path and status
bars.

- **From the skin** (the default, an empty value) is the skin's font, or else
  the system font (monospace for the viewer and terminal).
- **System default** (`family = "system"`) keeps the system font whatever the
  skin says.

With either of them, a size you change in the dialog is kept and applies to that
font: the row says, for example, "From the skin, 13 pt".

A chosen font need not have every character: on Windows too, lcmd shows what it
lacks, such as Chinese or Arabic text, in another font.

```toml
[appearance.fonts]
file_list = { family = "DejaVu Sans", size = 11.0 }
terminal = { family = "DejaVu Sans Mono", size = 10.0 }
```

**Layout density** (From the skin, Regular or Compact), **Row density** and
**Icon size** on the same page change how much fits on the screen.
**Color scheme** chooses light or dark.

![The main window in the dark style](../screenshots/main-dark.png)

## Colour rules

Preferences > Appearance > **Entry coloring rules** colours names by pattern, for
example logs in orange and archives in blue. Each rule is a name mask and one of
five colours (red, orange, green, blue, purple). The **first** rule that matches
decides. The colours come from your theme, so they stay readable in light and
dark mode.

Masks are the same as in marking and search: `*.log;*.tmp`, `IMG_*`. They are
case-sensitive unless they start with `(?i)`, as in `(?i)*.jpg`.

```toml
[[color_rules]]
mask = "(?i)*.log;*.tmp"
css_class = "entry-color-warning"       # orange

[[color_rules]]
mask = "*.zip;*.tar.gz;*.7z"
css_class = "entry-color-accent"        # blue
```

The classes are `entry-color-error` (red), `entry-color-warning` (orange),
`entry-color-success` (green), `entry-color-accent` (blue) and
`entry-color-purple` (purple).

A marked file is drawn in the mark colour, whatever rule matches it.

## Order of names

Numbers in names are compared by value (`file2` before `file10`). Two switches in
**Preferences > Panels and layout** decide the rest, for every list of names:
panels, search results, Synchronize, duplicates, disk usage and Multi-rename.
Both are on by default.

- **Ignore case when sorting names**: `a` and `A` stand together. Off, capitals
  come before all small letters; with the next switch on, case then only orders
  names that are otherwise the same.
- **Sort names by the rules of your language**: `ł` stands after `l`, `ch` after
  `h` in Czech, `å ä ö` after `z` in Swedish.

The language is that of the system's sorting locale (`LC_ALL`, `LC_COLLATE`,
`LANG`; on Windows the regional format), which may differ from the language of
lcmd's texts. In the `C` or `POSIX` locale, or with the second switch off, names
are ordered by character code, so accented letters follow `z`.

Sizes and other numbers with decimals use the decimal separator of your number
locale (`LC_NUMERIC`; on Windows the regional settings): `1,46 KiB` in Polish.
Scripts, exported file lists and configuration files always use `.`, and a size
you type may use either.

## User commands

You can add your own commands that run a program or a script. They work like
built-in ones: in the command palette, the main menu (Commands > User commands),
the toolbar, the function-key bar and with a shortcut.

Edit them in **Preferences > User commands**: add, edit, duplicate, delete and
reorder them, and try one with **Test run** on the files the panels show now.
They are stored as `[[user_commands]]` in `settings.toml`.

| Field | What it is |
|---|---|
| **Title** | The name shown |
| **Id** | The command is `user.<id>`: letters, digits, `.`, `-` and `_`. It follows the title until you edit it |
| **Icon**, **Category** | Optional; the icon is a symbolic icon name |
| **Runs** | **A program**, or **A script** ([below](#script-commands)) |
| **Program** | A name found in `PATH`, or a path |
| **Arguments** | One [template](#placeholders-in-arguments) per line |
| **Run in** | The folder it starts in: that of the active panel, of the other panel, or a chosen one |
| **Run** | Where the program runs, see below |

Where a program runs:

- **In the background**: a separate process with no window.
- **In the embedded terminal**: the line is typed into the terminal's shell,
  which is shown. Where lcmd has no embedded terminal, an external one is used.
- **In an external terminal**: a new window of it (`terminal.external_command`).
  The window stays open until you press Enter.

Options:

- **Show the output** (background only): waits for the program and shows what it
  printed, up to 4 MiB, with the exit code and a **Copy output** button.
- **Refresh the panels afterward** (not in an external terminal, whose end lcmd
  cannot see).
- **Ask before running**: shows the command line first.
- **Run through the shell**: see [below](#how-arguments-are-passed).

Errors, such as a program that is not found or a non-zero exit code, are shown as
a notice with the command's name.

### Placeholders in arguments

Arguments are templates with placeholders in braces; write `{{` and `}}` for a
brace. (These are not the expressions of [custom columns](#custom-columns).)

| Placeholder | Value |
|---|---|
| `{path}`, `{name}`, `{stem}` | The file under the cursor: full path, name, name without extension |
| `{marked}` | Each marked file as its own argument (full paths); the file under the cursor when nothing is marked. Must be an argument by itself |
| `{marked_names}` | The same, as names without folders. Must be an argument by itself |
| `{marked_list}` | The path of a temporary file that lists the marked files (as `{marked}`), one path per line (UTF-8; on Linux the bytes of the names). Use it for programs that read a list, or for very many files |
| `{dir}`, `{other_dir}` | The folder of the active and of the other panel |
| `{other_path}`, `{other_name}`, `{other_stem}` | The file under the cursor of the other panel |
| `{ask:Prompt text}` | A value you type in a dialog when the command runs; the same prompt is asked once |

lcmd deletes the `{marked_list}` file when the program ends. On Windows, after a
command in an external terminal it stays in `%TEMP%` as `lcmd-list-*.txt`. In
[portable mode](windows.md#portable-mode) it is in `lcmd-data` and removed when
lcmd quits.

Placeholders that need a file path work only with local files and folders. For
files in an archive or on a server or cloud storage, the command is refused with
a message.

### How arguments are passed

Without the shell, the program gets the arguments as a list, so a file name can
never add arguments or shell syntax, whatever it contains (spaces, quotes,
`$(…)`, backticks, `;`, line breaks, or names on Linux that are not valid
UTF-8). But a name that starts with `-` may be taken for an option: write
`./{name}`, or use `{path}`, when that matters.

With **Run through the shell**, the program text goes into the line as you typed
it (so it may hold a pipe or redirection), and every argument is quoted for your
shell (`terminal.shell`, else `$SHELL`; sh, bash, zsh and fish on Linux,
PowerShell and cmd on Windows). The embedded terminal always gets a line quoted
for the shell that runs there.

Some values cannot be passed safely, and the command is then refused with a
message: cmd with `"`, `%`, `^` or a line break; Windows PowerShell with a `"`
followed by whitespace. This concerns typed values, as Windows file names have no
`"`.

A command line is limited to 512 KiB on Linux, 30 000 characters on Windows, and
128 KiB for one argument. With too many files, lcmd refuses and suggests
`{marked_list}`.

### Script commands

A script command holds a [Rhai](https://rhai.rs/book/) script, edited like the
Multi-rename script (colours, completion with **Ctrl+Space**). The script sees
the panels (`cursor`, `marked`, `selection`, `files`, `folder`, and the same for
the other panel). It can do what you could do in the window:

- navigate a panel, open a tab, refresh;
- mark files by any condition;
- copy, move or delete files (the normal jobs, questions and undo);
- put text on the clipboard, show a message, ask for a text or a choice;
- run another command;
- start or run programs with an argument list (`run` waits and returns the exit
  code and the output, up to 4 MiB).

It cannot read or write files, or start processes, in any other way. With **Ask
before running**, each program is shown before the script starts it. In that
question, **Also the other programs of this run** together with **Run** lets the
rest of the programs of this one run start without being shown first; the next
run asks again. A script that runs longer than a second shows a notice with
**Cancel**; an error names the line. For example:

```rhai
let big = files.filter(|f| !f.is_dir && f.size > 1024 * 1024);
set_marks(big);
copy_files(big, other_folder);
```

All variables, functions and limits are in
[User command scripts](../SCRIPTING.md#user-command-scripts).

## Languages

lcmd follows the language of your system. To choose another, use Preferences >
General > Language (`interface.language`): "System default", English or an
installed translation. Restart lcmd to apply it.

lcmd is available in English, Čeština, Dansk, Deutsch, Eesti, Ελληνικά, Español,
Français, Italiano, Latviešu, Lietuvių, Magyar, Norsk bokmål, Polski, Português
(Portugal), Română, Slovenčina, Suomi and Svenska. The translations were made by
machine and have not all been reviewed by native speakers. Corrections and new
languages are welcome: see [Translating lcmd](../TRANSLATING.md). Text without a
translation stays English.

Your choice also works when the system locale is `C`, `POSIX` or `C.UTF-8`
(common in containers): lcmd restarts itself once with an installed locale for
messages only. If no suitable locale is installed, lcmd stays in English and says
so on stderr.

## Desktop environments

lcmd is built for GNOME and KDE Plasma alike.

- **Skin.** "Follow desktop", the default, takes colours, fonts, corner radius
  and icon theme from KDE Plasma (`kdeglobals`), colours and fonts from
  Dux (DankMaterialShell), and on Windows the accent colour (on Windows 11 also fonts
  and corners). It follows changes. See
  [Follow desktop](skins.md#follow-desktop). Five skins are
  [built in](skins.md#the-built-in-skins) (Ledger, Linen, Blossom, Pixels and
  Pitch black), and your own skin can add
  [pictures](skins.md#pictures-images) and [icons](skins.md#icons-icons).
- **Light and dark.** "Follow system" uses the colour scheme the desktop
  announces through the settings portal. GNOME provides it. On KDE install
  `xdg-desktop-portal-kde` (and `xdg-desktop-portal-gtk` for GTK settings such as
  the window buttons). Without a portal lcmd is light; "Light" and "Dark" always
  work.
- **Icons.** lcmd brings its own interface icons as a fallback, so none is
  missing with Breeze or another theme. If your theme has an icon under another
  name (as Breeze does for the list view), lcmd uses it. File type icons come
  from your icon theme (on Windows, see
  [above](#icon-themes-and-accent-colour)).
- **Notifications.** By default messages are toasts inside the window. Choose
  "System" in Preferences > General > Notifications (`general.notifications =
  "system"`) for desktop notifications (through the portal in Flatpak); it
  applies at once. Only results that may arrive while you look elsewhere go
  there: job summaries (with a **Show** button that brings lcmd forward), the
  result of a shell command, and failures of background work. Errors are sent
  with high priority. Replies to what you just did stay toasts. Without a
  notification service, and on Windows, every message is a toast.
- **Terminal.** Without a configured command, "Open terminal here" tries your
  desktop's terminal first: `konsole` on KDE, `ptyxis`, `gnome-terminal` or
  `kgx` on GNOME, `xfce4-terminal` on Xfce, then `x-terminal-emulator` and other
  common terminals. `XDG_CURRENT_DESKTOP` decides.
- **Clipboard.** Copy and cut work with Nautilus, Dolphin and other file
  managers (`text/uri-list`, `x-special/gnome-copied-files`,
  `application/x-kde-cutselection`). Files in archives and on servers can be
  pasted and dropped only in lcmd.
- **Network places** other than SFTP, FTP, FTPS and cloud storage need GVfs
  backends, which KDE does not install by default
  (see [Network places](network.md#what-you-need)). Saved passwords use GNOME
  Keyring or KDE Wallet with its Secret Service interface (`ksecretd`); without
  one they are [stored encrypted](network.md#where-passwords-are-kept).
- **Default applications** come from `mimeapps.list` and the desktop's own
  `<desktop>-mimeapps.list` (for example `kde-mimeapps.list`).

## The configuration files

lcmd keeps its settings in a few small TOML files, so you can back up and share
the ones that make sense.

| File | Holds | Back up | Share between computers |
|---|---|---|---|
| `settings.toml` | behaviour, shortcuts, toolbar and button bar, view modes, colour rules, custom columns, rename presets and scripts, user commands, language, theme and layout choices | yes | yes |
| `desktop.toml` | what depends on the system or desktop: terminal and shell commands, editor, associations, fonts, icon themes, notifications | yes | between similar systems |
| `machine.toml` | this computer: bookmarks, network locations, buffer sizes, parallel jobs, archive limits | yes | no |
| `secrets.toml` | encrypted passwords of saved network locations and plugins (only if you saved one) | no | never |
| `state.toml` | what lcmd remembers: last pack, copy and disk usage choices, panel ratio, terminal height | no | no, safe to delete |

The [settings of plugins](plugins.md#settings-of-a-plugin) are in
`settings.toml` (`[plugin_settings."<id>"]`), except those that mean something on
this computer only, such as a path, which are in `machine.toml`
(`[plugin_settings_here."<id>"]`). The last answers of a plugin's forms are in
`state.toml`. A [portable copy](windows.md#portable-mode) does not rewrite paths
in the settings of plugins for the drive it is on, so check them on another
computer.

To share your "dot files", copy `settings.toml` (and `desktop.toml` for a similar
system) to the other computer.

| System | Folder of the first four files | Folder of `state.toml` |
|---|---|---|
| Linux | `~/.config/lcmd/` (`$XDG_CONFIG_HOME/lcmd/`) | `~/.local/state/lcmd/` (`$XDG_STATE_HOME/lcmd/`) |
| Flatpak | `~/.var/app/io.github.mrgryzon.lcmd/config/lcmd/` | `~/.var/app/io.github.mrgryzon.lcmd/.local/state/lcmd/` |
| Windows | `%APPDATA%\mrgryzon\lcmd\config\` | the same folder |
| Another place | start lcmd with `--config-dir DIR` or set `LCMD_CONFIG_DIR`; all files, the session included, are kept in `DIR` | the same folder |
| Next to the program (USB stick) | create a folder `lcmd-data` beside the program (see [Portable mode](windows.md#portable-mode)); `--config-dir` and `LCMD_CONFIG_DIR` still win | the `lcmd-data` folder |

**Editing by hand.** Close lcmd first, or the next change in Preferences can
overwrite your edit.

- Unknown keys are kept. A value that is not valid falls back to its default.
- When a file cannot be read, lcmd says at start which file, which line and what
  is wrong (under **Details**), and uses the defaults until you fix it. A copy is
  kept beside it (`settings.toml.bak`, then `.bak.1` and so on; an older copy is
  never replaced). The file itself is left alone until you change one of its
  settings in lcmd.
- Before you add a `[[name]]` block, delete a line `name = []` if the file has
  one (files written by older versions do): TOML does not allow both.
- A key in the "wrong" file is still read, and moved to the right file at the
  next save. If a key is in two files, the file it belongs in wins.
- A single `lcmd.toml` is split into these files at the first start and renamed
  to `lcmd.toml.bak`. If both exist, the new files win.
- Tabs, histories and window state are kept apart, in the session.

Rename presets and scripts are described in
[Multi-rename](../MULTI_RENAME.md#presets-and-scripts).

An example with the settings most people change, one block per file:

```toml
# ~/.config/lcmd/settings.toml

# The toolbar (keys outside any [table] come first in the file), by command. "view-mode" is the view menu button.
toolbar = ["back", "forward", "up", "home", "refresh", "new-tab", "view-mode", "panel.quick-search", "file.search"]

[general]
date_format = "%d.%m.%Y %H:%M"     # how dates are shown
size_units = "auto_si"             # auto_iec, auto_si, bytes, fixed_kib, fixed_mib, fixed_gib
use_trash = true                   # F8 moves to the Trash
confirm_delete = true              # ask first

[appearance]
theme = "dark"                     # system, light, dark
accent_color = "teal"              # system, blue, teal, green, yellow, orange, red, pink, purple, slate
file_icon_theme = "Papirus"        # "" follows the system; else the folder name of an icon theme
interface_icon_theme = ""          # same, for toolbar, menu and button icons

[file_ops]
conflict_policy = "ask"            # ask, skip, replace, rename

[keymap.bindings]
"file.search" = ["<Alt>F3", "<Control><Shift>f"]

[[color_rules]]
mask = "(?i)*.log;*.tmp"
css_class = "entry-color-warning"

[[custom_columns]]
id = "kib"
title = "KiB"
template = '{size / 1024}'
align = "end"

[[view_modes]]
id = "custom"
name = "With KiB"
kind = "columns"
columns = [{ id = "name" }, { id = "custom:kib", width = 80 }, { id = "modified" }]
```

```toml
# ~/.config/lcmd/desktop.toml

[general]
editor_cmd = "code %f"             # F4; empty: the desktop's text editor

[terminal]
shell = "/usr/bin/fish"            # empty: $SHELL

[[associations]]                   # Enter on *.md runs this command
mask = "*.md"
command = "typora %f"

[programs]
run_on_enter = true                # Enter runs executable files

[[programs.rules]]                 # the first matching rule wins
kind = "script"                    # script, binary, appimage, batch, powershell,
mask = "*.py"                      # program, installer or any; mask is optional
action = "detached"                # terminal, detached, ask or open

[[programs.rules]]
kind = "script"
action = "terminal"
```

```toml
# ~/.config/lcmd/machine.toml

[file_ops]
max_parallel_jobs = 2
```
