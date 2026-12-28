# Scripting reference: expressions and templates

lcmd uses [Rhai](https://rhai.rs/book/) as its language for user-written
expressions. Wherever lcmd accepts a *template* (for example the value of a
custom panel column), you write text with `{ expression }` placeholders; each
expression is evaluated for one file or folder (the *entry*) and its value
replaces the placeholder.

```text
{name}                                  report.pdf
{fmt_size(size)}                        1.43 MiB
{format(modified, "%d.%m.%Y %H:%M")}    14.11.2023 22:13
{mode_string(entry["unix.mode"])}       -rw-r--r--
{ if is_dir { "<DIR>" } else { fmt_size(size) } }
UID {entry["unix.uid"]}, {entry["archive.method"]}
```

Custom columns are made in Preferences or in the configuration file; see
[Custom columns](guide/customization.md#custom-columns) in the user guide.

## Template syntax

- Text outside braces is copied as it is.
- `{ expression }` is replaced by the expression's value. White space around
  the expression does not matter. An empty placeholder (`{}`) is an error.
- `{{` and `}}` write literal braces: `{{{name}}}` gives `{report.pdf}`.
- A placeholder ends at the `}` that matches its `{`. Braces inside the
  expression do not end it when they belong to strings (`"}"`,
  `` `…${…}…` ``, `#"…"#`), characters (`'}'`), comments (`// }`, `/* } */`),
  blocks (`if … { … } else { … }`) or object maps (`#{ a: 1 }`).
- A placeholder may hold several statements; its value is the value of the
  last one: `{ let kib = size / 1024; kib + " KiB" }`. Variables defined in
  one placeholder are not visible in the next.
- How values are shown: `()` (a missing value) is empty, strings are shown
  as they are, times as `YYYY-MM-DD HH:MM:SS` (see `format` below), `true`
  and `false` as words, numbers in decimal.

Errors (an unterminated placeholder, a syntax error, an unknown variable or
function) are reported with a line and column in the template.

## The entry

Every expression can use these variables (read-only):

| Variable | Type | Value |
|---|---|---|
| `name` | string | file name |
| `ext` | string or `()` | extension as in the Ext column (none for folders and dotfiles) |
| `size` | integer or `()` | size in bytes (`()` for folders unless their size was calculated) |
| `modified`, `created`, `accessed` | Time or `()` | timestamps |
| `kind` | string | `file`, `directory`, `symlink` or `special` |
| `is_dir` | bool | a folder or a link to one |
| `is_link` | bool | a symbolic link |
| `hidden` | bool | hidden by the file system's convention (dot prefix and/or hidden attribute) |
| `entry` | Entry | any property by key: `entry["unix.uid"]` |

`entry["key"]` reads any property the file system reports: the standard keys
(`name`, `size`, `content_type`, `link.target`, `readonly`, `unix.mode`,
`unix.uid`, `unix.gid`, `unix.inode`, `unix.nlink`, `unix.dev`, `unix.allocated`,
`unix.ctime`, `win.attributes`, `win.hidden`, …) and those of specific file
systems (`archive.*` inside archives, `gvfs.*` on network places). A property
the entry does not have is `()`; test for it with `entry["key"] == ()`.

Property values become: yes/no → bool; numbers and sizes → integer (values
beyond 9223372036854775807 are capped); text → string; times → Time;
Unix permissions (`unix.mode`) and Windows attributes (`win.attributes`) →
integer (use `mode_string`, `octal` and `attr_string` to show them).

A template can use only what the listing of the folder already knows (and the
[fields of plugins](#fields-of-plugins)), so it never reads a file itself: `content_type` is there only where the file system reports
it while listing (network places, not local folders), the size of a folder only
once it was calculated, and photo or music details only in Multi-rename.

Where a template or script is edited, Ctrl+Space lists the variables, the
functions and the properties, with the values of the current file.

## Functions

The helper functions return an empty string when given `()`, so a missing
value just leaves the column empty.

| Function | Result |
|---|---|
| `fmt_size(n)` | size with binary units, as in the Size column: `1.43 MiB` |
| `fmt_size_iec(n)`, `fmt_size_si(n)` | binary (`KiB`, `MiB`) or decimal (`kB`, `MB`) units |
| `octal(n)` | octal digits: `octal(entry["unix.mode"] & 0o7777)` → `644` |
| `mode_string(m)` | `ls`-style permissions: `drwxr-xr-x` |
| `attr_string(a)` | Windows attribute letters `RHSDACE`: `RA` |
| `pad_left(v, n)`, `pad_right(v, n)` | `v` as text, padded with spaces to `n` characters |
| `pad_left(v, n, c)`, `pad_right(v, n, c)` | the same with the character `c`: `pad_left(42, 5, '0')` → `00042` |
| `text(v)` | `v` as the template would show it |
| `basename(path)` | last part of a `/` or `\` separated path |
| `stem(name)` | name without its extension: `report.tar.gz` → `report.tar` |
| `format(t, pattern)`, `t.format(pattern)` | the time `t` formatted (below) |
| `unix(t)` | seconds since 1970-01-01 00:00 UTC |
| `time(seconds)` | the Time that many seconds after 1970-01-01 00:00 UTC |

Times compare with `==`, `<`, `>` and so on, and `t1 - t2` is the difference
in seconds.

Rhai's own functions and operators are available as well: arithmetic
(integers and floating-point numbers, `/` on integers truncates), comparison,
`&&`, `||`, `!`, bit operations (`&`, `|`, `^`, `<<`, `>>`), `if`/`else`,
`switch`, loops, arrays, object maps, closures, string methods such as
`to_upper()`, `to_lower()`, `contains()`, `len()`, interpolated strings
(`` `${name} (${size})` ``) and maths such as `round()`. See the
[Rhai book](https://rhai.rs/book/) for the language.

### Time patterns

`format` understands these conversions (names are English):

| Pattern | Meaning | Pattern | Meaning |
|---|---|---|---|
| `%Y` | year (`2023`) | `%y` | two-digit year |
| `%m` | month `01`–`12` | `%d` | day `01`–`31` |
| `%e` | day, padded with a space | `%j` | day of the year `001`–`366` |
| `%H` | hour `00`–`23` | `%I` | hour `01`–`12` |
| `%p` | `AM` or `PM` | `%M` | minute |
| `%S` | second | `%s` | seconds since 1970 |
| `%a`, `%A` | `Tue`, `Tuesday` | `%b`, `%B` | `Nov`, `November` |
| `%u` | weekday `1`–`7`, Monday = 1 | `%w` | weekday `0`–`6`, Sunday = 0 |
| `%F` | `%Y-%m-%d` | `%T` | `%H:%M:%S` |
| `%R` | `%H:%M` | `%z` | UTC offset `+0100` |
| `%Z` | time zone abbreviation | `%%` | `%` |
| `%n`, `%t` | newline, tab | | |

Other `%` sequences are copied unchanged. Times are shown in lcmd's display
time zone (local time in the app).

## Rename expressions and scripts

Multi-rename uses the same language (the mask syntax is in
[MULTI_RENAME.md](MULTI_RENAME.md)).

**Mask expressions.** `[=expression]` in a rename mask inserts the
expression's value as text. The entry variables above describe the file as it
is on disk; four more are available:

| Variable | Type | Value |
|---|---|---|
| `counter` | integer | the step's counter value for this item |
| `index` | integer | 0-based position of the item in the list |
| `original` | string | the original file name |
| `media` | Media | [photo, music and video details](#photo-music-and-video-details) |

```text
[=pad_left(counter, 4, '0')]_[N]               0007_holiday
[=format(modified, "%Y-%m-%d")] [N]            2023-11-14 report
[=if size > 1048576 { "big_" } else { "" }][N]
[=["a", "b"][index % 2]]-[N]                   alternates a-… and b-…
```

The expression ends at the `]` that matches `[=`; brackets inside strings,
characters, comments and nested `[…]` are skipped. Syntax errors are reported
with their column in the mask; a runtime error (or a limit) makes only that
item an error.

**Rename script.** The script of a rename runs after all steps for every item
and returns the new name. Besides the entry variables it sees `original` (the
file's original name), `name` (the new name so far, which replaces the entry's
`name`; the file's own name is `entry["name"]`), `index`, `count` and `media`. A string
result is the new name, `()` keeps the name so far, any other value is turned
into text. The script may define functions and use several statements; its
last expression is the result.

```rhai
// number the files, upper-case the extension
let base = stem(name);
let suffix = if ext == () { "" } else { "." + ext.to_upper() };
base + "_" + pad_left(index + 1, count.to_string().len(), '0') + suffix
```

Scripts are compiled once and run under the limits below, per item.

### Photo, music and video details

In mask expressions and the rename script, `media` holds what the file says
about itself. Every value is `()` when the file does not record it:

| Value (`media.…`) | Type |
|---|---|
| `date_taken` | Date or `()`: a date and time without a time zone; `format(media.date_taken, "%Y%m%d")` |
| `camera_make`, `camera_model` | string or `()` |
| `width`, `height` | integer or `()` |
| `artist`, `album`, `title`, `genre` | string or `()` |
| `track`, `disc`, `year` | integer or `()` |
| `duration` | integer or `()`, in seconds |

```text
[=media.artist ?? "unknown"] - [=media.title ?? stem(original)]
[=format(media.date_taken, "%Y/%m")]/[N]
```

A file is skipped (it keeps its name and the preview says why) when an
expression or the script gives `()` or an empty text, or fails, and a
`media.…` value it names is missing. `??` gives a fallback. The files are read
only when `media` is used; see
[MULTI_RENAME.md](MULTI_RENAME.md#photo-music-and-video-details) for reading,
safety and the shorter placeholders such as `[=media.track:2]`.

`media` exists only in Multi-rename: in a custom column, a filter or another
template it is an error, because every file of the folder would have to be
opened.

### Samples

A new installation starts with these scripts in Multi-rename's "Saved script" list
(each begins with a comment saying what it does):

| Name | Effect |
|---|---|
| Sample: number files | `photo.jpg` becomes `photo_001.jpg` |
| Sample: date prefix | `report.pdf` becomes `2026-12-10 report.pdf` (modification date) |
| Sample: lower case, spaces to underscores | `My Photo.JPG` becomes `my_photo.jpg` |
| Sample: title case | `my HOLIDAY photo.JPG` becomes `My Holiday Photo.jpg` |
| Sample: clean up names | removes `\ / : * ? " < > \|`, collapses repeated spaces, `_` and `-`, trims |
| Sample: swap artist and title | `Artist - Title.mp3` becomes `Title - Artist.mp3` |
| Sample: normalise extensions | `.jpeg`, `.JPG` become `.jpg`, `.htm` becomes `.html`, others lower case |
| Sample: keep unchanged unless large | adds ` (large)` to files over 1 MiB; returns `()` for the rest |

Two sample presets come with them, "Sample: photos by date taken" and "Sample:
music as track - title" (see [MULTI_RENAME.md](MULTI_RENAME.md#examples)).

They are added once, when the configuration file is created (the first start with
that configuration folder). Existing installations do not get them, and once you
delete them they do not come back.

## Cookbook

Ready-made templates for custom columns (and, with the `[=…]` form, for
Multi-rename). Every example is checked by an automated test. Unless a recipe
says otherwise the file is `report.final.pdf`, 1 500 000 bytes, modified on
2023-11-14 at 22:13:20.

lcmd's numbers are whole numbers, so `/` drops the fraction (`7 / 2` is `3`);
use `%` for the remainder.

### Sizes

| Template | Result | Notes |
|---|---|---|
| `{fmt_size(size)}` | `1.43 MiB` | the same as the Size column |
| `{fmt_size_si(size)}` | `1.50 MB` | decimal units (1 MB = 1 000 000 bytes) |
| `{size / 1024} KiB` | `1464 KiB` | whole KiB; for a folder without a calculated size the cell stays empty (the calculation fails); use `fmt_size` to avoid that |
| `{size / 1000000}.{(size % 1000000) / 100000} MB` | `1.5 MB` | one decimal by hand |
| `{pad_left(size / 1024, 8)}` | four spaces, then `1464` | a number padded to 8 characters |
| `{size} bytes` | `1500000 bytes` | exact size |

**Size classes.** A column that says how big a file is:

```text
{if size > 1048576 { "large" } else if size > 10240 { "medium" } else { "small" }}
```

For the file above (1.43 MiB) the result is `large`. A folder without a
size gives `small`, because a missing size is not greater than anything; add
`if is_dir { "" } else { … }` around it to leave folders empty.

### Dates and ages

| Template | Result |
|---|---|
| `{format(modified, "%d.%m.%Y %H:%M")}` | `14.11.2023 22:13` |
| `{modified.format("%A, %B %e")}` | `Tuesday, November 14` |
| `{format(modified, "%Y")}` | `2023` |
| `{modified}` | `2023-11-14 22:13:20` |

The patterns are listed under [Time patterns](#time-patterns).

**Age in days.** There is no "now" in the language, so an age is measured
against a date you write down. `time(seconds)` makes a time from seconds since
1970 and `t1 - t2` is the difference in seconds; 86 400 seconds are a day. With
the reference date 2023-11-24 22:13:20 (`1700864000`):

```text
{(time(1700864000) - modified) / 86400} days      →  10 days
```

Change the number to move the reference date (`unix(modified)` shows the
number for any file, and `date -d 2024-01-01 +%s` prints it in a terminal).

### Names and extensions

| Template | Result |
|---|---|
| `{stem(name)}` | `report.final` |
| `{ext}` | `pdf` |
| `{ext.to_upper()}` | `PDF` |
| `{name.len()} characters` | `16 characters` |
| `{name.sub_string(0, 6)}` | `report` (6 characters from the start) |

For a file without an extension (`Makefile`) `{ext}` is empty.

**Replace characters.** String methods such as `replace` and `trim` change a
variable in place, so copy the name first (the last expression is the value):

```text
{ let n = name; n.replace("_", " "); n }           my_file.txt  →  my file.txt
```

**Group by type.**

```text
{switch ext { "pdf" => "PDF document", "txt" => "Text", _ => "Other" }}
```

`report.final.pdf` gives `PDF document`. A file without an extension gives
`Other`.

**Several tests.**

```text
{if name.ends_with(".pdf") || name.ends_with(".epub") { "document" } else { "other" }}
```

gives `document` for the example file.

**Interpolated text.** Backticks with `${…}` insert values:

```text
{`${name} (${size} bytes)`}                         →  report.final.pdf (1500000 bytes)
```

**Several statements.** The value of the last one is shown:

```text
{ let kib = size / 1024; kib + " KiB" }             →  1464 KiB
```

**Literal braces.** `{{` and `}}` give braces: `{{{name}}}` shows
`{report.final.pdf}`.

### Hidden files, missing values and properties

```text
{if hidden { "hidden" } else { "" }}                 →  (empty for the example)
{entry["unix.uid"] == ()}                            →  true when the file system has no owner
```

A property the file system does not report is `()`; helper functions such as
`fmt_size` turn it into an empty string, so such cells stay empty.

### Permissions

| Template | Result | Notes |
|---|---|---|
| `{mode_string(entry["unix.mode"])}` | `-rw-r--r--` | as `ls` shows them; empty where the file system has no Unix permissions |

### Image sizes, audio tags and other metadata

The properties editor (Alt+Return) reads the dimensions of images, the tags
and length of audio files, video tracks and more. These values are **not**
available to templates: only what the listing of the folder knows (the
variables above and the keys in `entry[…]`) can be used, so there is no
column for "image width" or "artist". Multi-rename is the exception: see
[photo, music and video details](#photo-music-and-video-details).

#### Fields of plugins

A [plugin that reads fields of files](guide/plugins.md#fields-of-files) adds
properties named `plugin.<plugin id>.<table>.<field>`, where the table and the
field are those of the plugin's manifest:

```text
{entry["plugin.org.example.text.stats.lines"]}
```

The name must be written out as one literal, so lcmd knows what to have read.
Numbers without a fraction and sizes are integers, other numbers floats, texts
strings, yes/no bool, dates Time and durations whole seconds. A field is `()`
until it has been read, when the file has none, for files that are not local and
when the plugin is off.

Custom columns have the values read for the rows on screen (and for the whole
folder when it is sorted by the column, up to 20,000 files); Multi-rename has
them read before the preview. A column that is exactly one field writes it as
lcmd writes sizes and dates, with the unit the plugin gives. Scripts of user
commands and other expressions do not have files read.

### In a custom column

Paste a recipe into the template field of **Preferences > Panels and layout >
Custom columns**, or put it into the configuration file and add the column to a
view mode (see [Custom columns](guide/customization.md#custom-columns)):

```toml
[[custom_columns]]
id = "kib"
title = "KiB"
template = '{size / 1024}'
align = "end"          # right-aligned, as numbers should be

[[custom_columns]]
id = "year"
title = "Year"
template = '{format(modified, "%Y")}'

[[view_modes]]
id = "full"
name = "Full"
kind = "columns"
columns = [
  { id = "name" }, { id = "custom:kib", width = 80 },
  { id = "custom:year", width = 70 }, { id = "modified" },
]
```

A template that is exactly one placeholder (`{size / 1024}`) sorts by its
value, so the KiB column sorts numerically; a template with other text sorts
as text (see [Sorting](#sorting)).

### In Multi-rename

The same expressions work inside `[=…]` in a mask (see
[MULTI_RENAME.md](MULTI_RENAME.md#rhai-expressions)):

```text
[=format(modified, "%Y-%m-%d")]_[N]       report.pdf  →  2023-11-14_report.pdf
[=pad_left(counter, 4, '0')]_[N]          holiday.jpg →  0007_holiday.jpg    (counter start 7)
```

## User command scripts

A user command of kind *script* (Preferences > User commands > Add command,
Runs: A script; see [User commands](guide/customization.md#user-commands)) runs a whole
Rhai script when you run the command (palette, shortcut, toolbar, menu,
function-key bar). The script text is kept in the configuration
(`script = """…"""` in the command's `[[user_commands]]` entry); scripts are
not loaded from `.rhai` files.

```rhai
// Mark the files over 1 MiB and copy them to the other panel.
let big = files.filter(|f| !f.is_dir && f.size > 1024 * 1024);
set_marks(big);
copy_files(big, other_folder);
```

A script sees the panels as they were when it started and acts only through
the functions below, which do what you could do in the window, in the order
the script calls them: a copy is the normal copy job (with its conflict
questions, progress and undo), a delete asks as Delete does, `navigate`
changes the folder as typing it in the path bar would. A script never reads or
writes files and never starts a process itself; the program functions are the
only way to start one, and they ask first when the command has "Ask before
running" on.

### Variables

| Variable | Value |
|---|---|
| `cursor` | the file under the cursor of the active panel (an `Entry`), `()` on `..` or in an empty folder |
| `marked` | the marked files of the active panel (an array of `Entry`) |
| `selection` | the marked files, or the file under the cursor when nothing is marked (what Copy or Delete would act on) |
| `files` | every file shown in the active panel, in its order (hidden or filtered files are left out, as on screen) |
| `folder` | the folder of the active panel, as text (a path, or an address such as `sftp://host/dir`) |
| `other_cursor`, `other_marked`, `other_files`, `other_folder` | the same for the other panel |
| `side` | the active panel: `"left"` or `"right"` |

An `Entry` has the properties `name`, `path` (the full path or address),
`ext`, `size`, `modified`, `created`, `accessed`, `kind`, `is_dir`, `is_link`
and `hidden`, read without parentheses (`cursor.size`), and any property by key
(`cursor["unix.uid"]`, see [The entry](#the-entry)). Arrays have Rhai's
methods, for example `len()`, `filter(|f| …)`, `map(|f| …)` and `push(x)`.

Functions that take *files* accept an entry, a name or path as text, or an
array of them. Names are files of the active panel; a path that is not
absolute is relative to the active panel's folder. *Folder* arguments are
text: a panel's `folder` or `other_folder`, an absolute path, an address, or a
path relative to the active panel's folder.

### Functions

| Function | What it does |
|---|---|
| `navigate([panel,] folder)` | shows `folder` in the active panel, or in `panel`: `"left"`, `"right"`, `"active"` or `"other"` |
| `open_tab([panel,] folder)` | opens `folder` in a new tab |
| `mark(files)`, `unmark(files)` | marks or unmarks these files in the active panel (files it does not show are ignored) |
| `set_marks(files)` | marks exactly these files in the active panel |
| `clear_marks()` | unmarks everything in the active panel |
| `refresh()` | reloads both panels |
| `set_clipboard(text)` | puts `text` on the clipboard |
| `message(text)` | shows `text` as a notice |
| `ask(prompt[, default])` | asks for a text; returns it, or `()` when the question is cancelled |
| `choose(prompt, options)` | asks to pick one of `options` (an array, 1 to 1 000 items); returns the chosen text or `()` |
| `confirm(question)` | asks a yes or no question; `true` for Yes |
| `copy_files(files, folder)` | starts copying the files into `folder` (a copy job) |
| `move_files(files, folder)` | starts moving the files into `folder` (a move job) |
| `delete_files(files)` | deletes the files as Delete (F8) does: it asks first (as set in Preferences) and moves them to the trash where there is one. The files must be shown in one panel |
| `delete_permanently(files)` | the same as Shift+Delete: deletes them permanently, after asking |
| `run_command(id)` | runs a command by its id, as the palette does: a built-in one such as `"panel.refresh"` or `"panel.toggle-hidden"`, or a user command `"user.<id>"`. A script command cannot run while another script runs in the window |
| `start(program, arguments)` | starts a program (for example a GUI program) and goes on at once; it keeps running when the script ends |
| `run(program, arguments[, options])` | runs a console program and waits for it; returns a map (below) |
| `run_shell(program, arguments[, options])` | like `run`, through your shell (the terminal shell from Preferences, else your login shell): `program` goes into the shell line as typed, every argument is quoted for the shell |

The jobs, deletes and commands start after the function returns: a script
cannot wait for a copy to finish, and the variables keep describing the panels
as they were at the start (`navigate` does not change `files`).

### Programs

`start`, `run` and `run_shell` take the program (a name looked up in `PATH`,
or a path) and an array of arguments. Each argument is passed to the program
as it is, never through a shell, so names with spaces, quotes or `$(…)` need no
escaping and cannot run anything. Text and numbers are passed as text; an
entry is passed as its exact path (also for names that are not valid UTF-8,
which `path` shows only approximately). A name that starts with `-` is passed
as it is: write `"./" + cursor.name` to avoid an option.

```rhai
let r = run("sha256sum", [cursor]);
if r.ok { set_clipboard(r.stdout.split(" ")[0]); } else { message(r.stderr); }

let counted = run("wc", ["-l"], #{ input: "a\nb\n", timeout: 10 });
message(`${counted.stdout}`);
```

The options of `run` and `run_shell` are a map: `input` (text given to the
program's standard input; without it the input is empty) and `timeout` (in
seconds; 10 minutes by default, at most 24 hours). The result is a map:

| Key | Value |
|---|---|
| `code` | the exit code, `()` when the program was stopped (a signal, the timeout) |
| `ok` | `true` for exit code 0 |
| `stdout`, `stderr` | the output as text (invalid UTF-8 is replaced); at most 4 MiB each |
| `truncated` | `true` when output beyond 4 MiB was dropped |
| `timed_out` | `true` when the timeout stopped the program |

Programs start in the command's folder ("Run in": the active panel's folder by
default, the other panel's or a chosen folder); a panel that is not a local
folder (an archive, a network folder) is refused with a message. Programs
always run with your own rights, also when the window is in administrator
mode, and see no saved passwords or passphrases. A program `run` waits for runs
in its own process group (a job object on Windows): when it ends, times out or
the script is cancelled, the programs it started in the background end with
it. With "Ask before running" on, lcmd shows each program with its arguments
before it starts; Cancel stops the script. Check "Also the other programs of
this run" before choosing Run to allow all the later ones at once: they are
then not shown before they run. The check is off in every question, holds only
until this run of the script ends (also when it fails or is cancelled), is not
saved, and covers `start`, `run` and `run_shell` only; the script's other
questions, such as `confirm` or the one before deleting, are asked as before.

### Running, cancelling and errors

A script runs in the background, one at a time per window. When it runs
longer than a second, a notice says so, with a Cancel button that stops it
(and a program it waits for). A copy or move into a folder that does not answer
(a share of a computer that is off) waits in the background: what the script
does next waits with it, so that its jobs are queued in order, and Cancel gives
all of it up. An error stops the script and says which
command failed, and where: *Command Tidy failed: script error at line 3,
column 5: …*. A question that is closed with Escape answers `()` (`false` for
`confirm`); the "Ask before running" question stops the script when it is
cancelled.

User command scripts have higher limits than expressions: 5 000 000
operations, strings up to 8 MiB, arrays up to 1 000 000 items and maps up to
10 000 entries, 32 nested calls, 1 024 variables and 128 functions, and 60
seconds of running time (time spent waiting for your answers and for programs
does not count). At most 10 000 actions (functions that change something) per
run. Expressions, templates, custom columns and the Multi-rename scripts
cannot call these functions: they keep the sandbox described under
[Limits](#limits).

## Editor

The Rhai editors of Multi-rename (the Script page, and the `[=expression]`
parts of the name and extension masks) colour the code: keywords, strings,
numbers, comments, operators, functions and the variables of the entry API
(such as `name`, `size` and `entry`) have their own colours, and an unterminated
string or comment is underlined as an error. The colours are Adwaita named
colours and follow the light and dark style.

The script field of a user command (Preferences > User commands) is the same
editor; its completion offers the variables and functions of
[user command scripts](#user-command-scripts) and the properties of entries
after a `.` (`cursor.si` → `size`).

Completion offers the variables the editor provides, the functions above,
Rhai's keywords and the names you declared with `let`, `const` or `fn`. Press
Ctrl+Space to open the list; it also opens by itself after a `.` and after two
typed characters. After a `.` it lists the methods of the value on the left
when its type is known (`modified.`, `name.`, `"text".`). Up, Down, Page Up and
Page Down move in the list, Enter or Tab insert the item (replacing the whole
word under the cursor), Escape closes the list without closing the dialog or
page, and a click inserts too. Nothing is offered inside strings and comments.

## Sorting

When a column made from a template is sorted, a template that is exactly one
placeholder sorts by the expression's value: numbers numerically, times
chronologically, strings in natural order (`file9` before `file10`, case
ignored), and empty values first. A template with any literal text sorts by
its text in natural order. So `{size}` sorts by size, but `{size} B` and
`{fmt_size(size)}` sort as text.

## Limits

Expressions run in a sandbox: they cannot read or write files, start
programs, use the network, load modules or use `eval`, and `print`/`debug`
output is discarded. `sleep` is not available (it would block without
counting operations). An expression that runs too long (more than 50 000
operations, e.g. an endless loop), builds a string over 64 KiB, an array over
10 000 items or a map over 1 000 entries, or nests calls or expressions too
deeply is stopped with an error. A custom column whose template runs out of
operations for ten files is not run any more (its cells stay empty and lcmd says
so) until the columns change.
