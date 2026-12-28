# Multi-rename reference

lcmd's multi-rename follows Total Commander's mask syntax and adds Rhai
expressions and scripts. This page describes masks, options and checks; how to
open the tool is in [File tools](guide/file-tools.md#multi-rename).

A rename is a **pipeline** of one or more **steps** followed by an optional
**script**. Items are renamed in the order of the list (the counter follows
that order; you can sort by name, extension, date or size and move items up and
down).

## Masks

A step has a *name mask* and an *extension mask*. The new name is the name mask
result, then `.` and the extension mask result (no dot when the extension is
empty). Placeholders work in both masks; text outside brackets is copied as it
is. Without an extension mask the original extension is kept, unless the name
mask itself contains `[E]`.

Placeholders are case-sensitive. Positions count from 1 and are Unicode
characters (scalar values, not grapheme clusters), so a combining accent counts
as a character of its own.

| Placeholder | Result |
|---|---|
| `[N]` | name without extension (the part before the last dot; a leading dot does not start an extension) |
| `[E]` | extension without the dot |
| `[P]` | name of the parent folder |
| `[G]` | name of the grandparent folder |
| `[C]` | the counter (below) |
| `[d]` | modification date in the locale's format, `/` replaced with `-` |
| `[t]` | modification time in the locale's format, `:` replaced with `.` |
| `[Y]`, `[YYYY]` | year, 4 digits |
| `[YY]` | year, 2 digits |
| `[M]` `[D]` | month, day, 2 digits |
| `[h]` `[m]` `[s]` | hour, minute, second, 2 digits |
| `[U]` `[L]` `[F]` `[n]` | case modifiers (below) |
| `[=expression]` | Rhai expression (below) |
| `[=media.artist]`, … | a value of the photo, song or video ([below](#photo-music-and-video-details)) |
| `[[]` and `[]]` | a literal `[` and `]` |

Dates are the file's modification time (creation time when it has none), in
local time; a file without a time gives empty text.

### Ranges

`[N]`, `[E]`, `[P]` and `[G]` accept a range of characters; without a letter,
`[2-5]` takes characters of the whole name *including* the extension.

| Form | Meaning |
|---|---|
| `[N2-5]` | characters 2 to 5 |
| `[N2,5]` | 5 characters starting at the 2nd |
| `[N2-]` | from the 2nd character to the end |
| `[N-8,5]` | 5 characters starting at the 8th from the end |
| `[N-8-5]` | from the 8th from the end to the 5th from the end |
| `[N2--5]` | from the 2nd character to the 5th from the end |
| `[N-5-]` | from the 5th from the end to the end |

Out-of-range values are clamped and an empty range gives empty text:
`[N3-99]` is the rest of the name from the 3rd character, `[N9-12]` on a short
name is empty. `0` counts as 1.

### Counter

The step's counter has a start value, a step (may be negative) and a number
of digits (zero padded). Inline forms override parts of it for one
placeholder: `[C10+5:3]` (start 10, step 5, 3 digits), `[C10]`, `[C+5]`,
`[C10-2]`, `[C:3]`. The item at position *i* (from 0) gets `start + step × i`.

Alphabetic counters start with letters: `[Caa+1]` counts `aa`, `ab`, … `az`,
`ba`, … The letters are digits of a base-26 number with `a` as zero; the
width is the number of start letters (or `:n`) and a longer value grows
instead of wrapping (`zz` + 1 = `baa`). Upper-case start letters give
upper-case output. The step counts values and a counter never goes below `a`.
A text such as `[Camera]` is therefore the alphabetic counter starting at
`amera`.

### Case modifiers

`[U]` upper-case, `[L]` lower-case, `[F]` first letter of each word in
upper-case and the rest lower-case, `[n]` original case. A modifier applies to
everything that follows it in the same mask (literal text and expression
results too) until the next modifier: `[U][N]-[n][E]` gives `PHOTO-jpg`.

### Expressions

`[=expression]` evaluates a Rhai expression for the item and inserts its value
as text (as in templates). The expression ends at the `]` that matches the
`[=`: brackets inside strings, characters, comments and nested `[...]` do not
end it (`[=["a","b"][index % 2]]`). Besides the entry API of
[SCRIPTING.md](SCRIPTING.md) (`name`, `ext`, `size`, `modified`,
`entry["unix.uid"]`, helpers such as `pad_left`), expressions see:

| Variable | Value |
|---|---|
| `counter` | the step's counter value for this item (a number) |
| `index` | 0-based position of the item |
| `original` | the item's original file name |
| `media` | the photo, music and video details ([below](#photo-music-and-video-details)) |

`name`, `ext` and the other entry variables are those of the original file,
not of the previous step. Example: `[=pad_left(counter, 4, '0')]_[N]`,
`[=format(modified, "%Y%m%d")]`.

### Errors

A mask that cannot be read (an unterminated `[`, a malformed placeholder such
as `[N5]` or `[C1+]`, an expression with a syntax error) is reported with the
column of the placeholder; for an expression also with the position inside
it. Bracket text that does not look like a
placeholder (`[2020]`, `[Final]`) is copied unchanged. An expression that fails
while running (division by zero, a limit) makes only that item an error. The
plan cannot be executed while any item has an error.

### Photo, music and video details

What a picture, a song or a video says about itself can be part of a name:

| Placeholder | Result |
|---|---|
| `[=media.date_taken]` | when the photo was taken, `2024-05-06 07.08.09` |
| `[=media.date_taken:Y-M-D]` | the same date in your format (below) |
| `[=media.camera_make]`, `[=media.camera_model]` | camera maker and model |
| `[=media.width]`, `[=media.height]` | size in pixels of a picture or video, as stored (an EXIF rotation is not applied) |
| `[=media.artist]`, `[=media.album]`, `[=media.title]`, `[=media.genre]` | tags |
| `[=media.track]`, `[=media.disc]` | track and disc number, without the total |
| `[=media.year]` | the year of the date tag |
| `[=media.duration]` | length, `3.25`, or `1.02.03` from an hour on |

After `:` come, as in the other placeholders:

- a number of digits, zero padded, for `track`, `disc`, `year`, `width` and
  `height`: `[=media.track:2]` gives `03`;
- a character range as in `[N2-5]`, for every value but the date:
  `[=media.artist:1-3]`, `[=media.album:-4-]`;
- for `date_taken`, the letters of the date placeholders: `Y` or `YYYY`, `YY`,
  `M`, `D`, `h`, `m`, `s`, `d`, `t` (a doubled `MM`, `DD`, `hh`, `mm`, `ss` is
  the same as a single letter); other characters are copied, and `/` moves into
  [subfolders](#moving-into-subfolders). The date is the one the camera wrote,
  not converted between time zones.

The case modifiers work on them as on everything else.

**A file without the value keeps its name.** The preview shows the reason in
its status ("This file has no date taken"; "Show: Problems" lists such files
too), and the other files are renamed. Its counter value is still used up. To
rename it anyway give a fallback text with `??`:
`[=media.date_taken:Y-M-D ?? "undated"]`, `[=media.track:2 ?? "00"]`.

Anything else inside `[=…]` is a Rhai expression, where `media.artist` is `()`
when absent ([SCRIPTING.md](SCRIPTING.md#photo-music-and-video-details)), so
`[=media.artist ?? media.camera_make ?? "unknown"]` works too. A file is also
skipped when an expression or the script gives nothing (`()` or an empty text)
or fails and a `media.…` value it names is missing.

**Reading.** The files are read only when a mask, a step or the script uses
`media`, only the listed ones, in the background with the progress in the status
line; Rename waits until all are read. Each file is read once while the tool is
open. Changing the masks so that no value is needed, or closing the tool, stops
the reading. Only the beginning and the tag parts of a file are read (at most
16 MiB). Items in archives and on servers cannot be renamed by Multi-rename and
are not read; folders have no values.

**Safety.** The values come from the files, so they cannot be trusted: `/` and
`\` become `-` (a tag never moves a file into another folder), control
characters and newlines become spaces, leading dots and surrounding spaces are
removed, and the new name then passes the usual [checks](#validation) (reserved
names, length).

Custom columns, filters and other templates do not have `media`: every file of
a folder would have to be opened.

## Search and replace

Applied to the name after the masks of the step (to the name and extension
when "include extension" is on).

- **Plain**: `?` matches one character, `*` any run of characters; everything
  else is literal; the replacement is literal. Case is ignored unless "case
  sensitive" is on.
- **Several pairs** are separated by `|`: search `ä|ö|ü` with replace
  `ae|oe|ue`. Pairs are applied one after the other. A single replacement
  without `|` is used for every search; otherwise a missing replacement is
  empty and extra replacements are ignored.
- **RegEx**: the search is one regular expression
  ([Rust syntax](https://docs.rs/regex/latest/regex/#syntax)); the replacement
  can use `$1`, `${1}` and `${name}` (`$$` is a dollar sign; write `${1}a`, not
  `$1a`). A replacement that names a group the search does not have (`$1_old`
  names the group `1_old`) is replaced with nothing: the dialog warns below the
  fields and says how to write it (`${1}_old`). Your text is not changed.
- **Subst.**: when the search matches, the whole name (without the extension
  unless "include extension" is on) becomes the replacement, with the match's
  groups in RegEx mode. An empty search always matches; with several pairs the
  first one that matches wins.

- **Only first** ("1x"): every search replaces only its first match in the
  name (plain, wildcard and RegEx; with `|` pairs each pair changes its own
  first match). It has no effect with Subst.

An invalid regular expression is an error on every item.

## Case of the result

After search and replace the name (not the extension) can be converted to
lower-case, upper-case or "Title Case" (first letter of each word).

## Next step

Steps are applied in order; the names produced by a step are the input of the
next. Each step has its own masks, counter, search and replace and case; in a
later step `[N]`/`[E]` refer to the previous step's result, while `[P]`, `[G]`,
the dates, `media` and the entry variables still describe the file.

## Script

After the last step an optional Rhai script can change each name. It sees the
entry API and

| Variable | Value |
|---|---|
| `original` | the file's original name |
| `name` | the new name so far (this replaces the entry's `name`; use `entry["name"]` for the file's current name) |
| `index` | 0-based position of the item |
| `count` | number of items |
| `media` | the photo, music and video details ([below](#photo-music-and-video-details)) |

and returns the new name as a string; `()` (for example an `if` without
`else`) keeps the name. The script is compiled once and runs for each item
under the usual sandbox limits; a failure makes that item an error. See
[SCRIPTING.md](SCRIPTING.md#rename-expressions-and-scripts).

## Validation

Besides mask and script errors an item is an error when its new name (each
folder name in it, see below) is empty, `.` or `..`, contains `NUL` or a
character the file system does not allow (`\`, `:`, `<`, `>`, `"`, `|`, `?`,
`*` and control characters on Windows file systems, FAT and SMB shares), is a
reserved device name there (`CON`, `nul.txt`) or ends with a dot or a space
there, exceeds the length limit (255 bytes, or 255 UTF-16 units on Windows
file systems), is produced by more than one item (ignoring case where the file
system does), or already exists and is not itself being renamed. The rules
come from the file system of the item's folder, and renaming must be possible
there: an item on a read-only mount gets "This folder is on a read-only mount
(ext4)". Only items in local folders can be renamed; an item elsewhere gets
the reason or "Multi-rename works only in local folders". Items whose name does
not change are not checked.

## Moving into subfolders

A `/` in a new name (also `\` on file systems with Windows paths) moves the
item into folders **below the folder it is in**, creating the ones that are
missing: `[Y]/[M]/[N]` sorts photos into year and month folders, `old/[N]`
moves the items into `old`. This works for files and for folders.

The new name is always relative to the item's folder and can never leave it.
These are errors of the item:

- an absolute path (`/tmp/x`; `C:…` and a leading `\` on Windows file
  systems);
- an empty folder name (`a//b`, a trailing `/`), `.` or `..` anywhere;
- a folder on the way that is a **symbolic link** (links are never followed,
  so a link to elsewhere cannot carry items out of the folder) or a file;
- a folder name the file system cannot store (the rules above, per name);
- a missing folder where the file system does not allow creating folders;
- a folder moved into itself (`[N]/inner` on a folder).

Between items:

- two items with the same target, also when they differ only in case on a
  case-insensitive file system (two spellings of a *new folder* there are one
  folder);
- moving an item into a folder that another item renames (by its old name),
  or into a folder that is another item's new name, and renaming an item
  inside a folder that is also renamed. Rename the folders first and move
  items into them in a second batch; the error says so. Moving several items
  (also folders) into one new folder, and swapping names, work in one batch.

A plan is carried out in the order of the list, except that an item whose new
name is still the old name of another one comes after it. Each item goes to its
target in one step, and the missing folders are created just before. Only items
that need each other's names (a swap, a circle, a change of case only) are first
moved to temporary names in their folders, then to their targets. Right before
each step the folders on the way are checked again, without following links: a
folder replaced by a symbolic link after the preview was made stops the
batch. If a step fails, everything done so far is rolled back
and the folders the batch created are removed when empty; what cannot be rolled
back is named and can still be undone. Cancel stops the batch between two items
(a circle under way is taken back): what is renamed by then stays so and can be
undone. A file that another program makes under a new name is never replaced: the
step fails. A folder replaced in exactly the moment between a check and its step is
not noticed; the check before every step keeps that window small.

## Examples

![The Multi-rename page](screenshots/multi-rename.png)

Every example below is checked by an automated test, so the results shown are
what lcmd produces. Fields are named as in the Multi-rename dialog (Name mask,
Extension mask, Counter start / step / digits, Search for, Replace with and
the switches under them). A field an example does not mention is left at its
default: the counter starts at 1, steps by 1 and has 3 digits, the extension
is kept, and search and replace and the case change are off. Dates are the
files' modification times; the examples use 2023-11-14 22:13:20. Each result
line reads `old name → new name`.

### Numbering

**Number photos with a prefix.** Name mask `Holiday_[C]`:

```text
IMG_0412.jpg → Holiday_001.jpg
IMG_0413.jpg → Holiday_002.jpg
```

**Keep the old name and add a padded number.** Name mask `[N]_[C10+5:3]`
(start 10, step 5, 3 digits, set inline instead of in the counter fields):

```text
a.txt → a_010.txt
b.txt → b_015.txt
```

**Two digits.** Name mask `[N]_[C]` with Counter digits 2:

```text
a.txt → a_01.txt
b.txt → b_02.txt
```

**Count down.** Name mask `[C]-[N]` with Counter start 10, step -1, digits 2:

```text
a.txt → 10-a.txt
b.txt → 09-b.txt
```

**Letters instead of numbers.** Name mask `[Caa]`:

```text
a.txt → aa.txt
b.txt → ab.txt
c.txt → ac.txt
```

The counter follows the order of the list in the dialog. Use "Order" or the
arrow buttons (Alt+Up / Alt+Down) to decide which file gets 001.

### Names from dates and folders

**Date in front of the name.** Name mask `[YYYY]-[M]-[D]_[N]`:

```text
report.pdf → 2023-11-14_report.pdf
```

**Short date and time.** Name mask `[N]_[YY][M][D]-[h].[m]`:

```text
report.pdf → report_231114-22.13.pdf
```

**Folder name in front.** Name mask `[P]_[N]` for a file in a folder called
`Holiday`:

```text
Holiday/a.jpg → Holiday/Holiday_a.jpg
```

**Grandparent and parent.** Name mask `[G]-[P]-[N]` for
`Photos/Holiday/a.jpg`:

```text
a.jpg → Photos-Holiday-a.jpg
```

**Sort photos into year and month folders.** Name mask `[Y]/[M]/[N]` (the
folders are created below the file's own folder; see
[Moving into subfolders](#moving-into-subfolders)):

```text
sunset.jpg → 2023/11/sunset.jpg
```

### Case and parts of the name

**Upper case name, lower case extension, joined with a dash.** Name mask
`[U][N]-[n][E]` (the extension is part of the name mask here, so it gets no
dot of its own):

```text
photo.jpg → PHOTO-jpg
```

**Capitalise every word.** Name mask `[F][N]`:

```text
my holiday photo.jpg → My Holiday Photo.jpg
```

**Lower-case the extension only.** Name mask `[N]`, Extension mask `[L][E]`:

```text
PHOTO.JPG → PHOTO.jpg
```

**Lower-case the name with the case option.** Name mask `[N]` and "Case of the
name" set to "Lower case". The extension is not changed:

```text
My Photo.JPG → my photo.JPG
```

**Take part of the name.** Characters are counted from 1.

| Name mask | `holiday_001.jpg` becomes |
|---|---|
| `[N1-3]` | `hol.jpg` |
| `[N5,3]` | `day.jpg` |
| `[N-3-]` | `001.jpg` |
| `x[N3-99]` | `xliday_001.jpg` |

### Changing the extension

**Another extension.** Name mask `[N]`, Extension mask `txt`:

```text
notes.md → notes.txt
```

**Only the last extension changes.** Name mask `[N]`, Extension mask `bak`:

```text
archive.tar.gz → archive.tar.bak
```

**Drop the extension.** Name mask `[N]` with "Drop the original extension"
on and an empty Extension mask:

```text
notes.md → notes
```

**Add text to a file without extension.** Name mask `[N]-copy`:

```text
README → README-copy
```

### Search and replace

**Spaces to underscores.** Search for ` ` (a space), Replace with `_`:

```text
my holiday photo.jpg → my_holiday_photo.jpg
```

**Several replacements at once.** Search for `ä|ö|ü`, Replace with
`ae|oe|ue` (the pairs are applied one after the other):

```text
Müller_für.txt → Mueller_fuer.txt
```

**Wildcards.** Search for `IMG_*`, Replace with `Photo_` (`*` matches any run
of characters, here everything after `IMG_` in the name, so the rest of the
name is replaced too):

```text
IMG_2023.jpg → Photo_.jpg
```

**Only the first match.** Search for `-`, Replace with `_`:

| Only first | `a-b-c.txt` becomes |
|---|---|
| off | `a_b_c.txt` |
| on | `a_b-c.txt` |

**Regular expression with groups.** Switch "Regular expression" on. Search
for `^IMG_(\d{4})(\d{2})(\d{2})_(\d{2})(\d{2})(\d{2})$`, Replace with
`$1-$2-$3 ${4}.$5.$6`. Search and replace sees the name without its
extension:

```text
IMG_20231114_221320.jpg → 2023-11-14 22.13.20.jpg
```

**Swap the two halves of a name.** Regular expression on, search `^(.*?) - (.*)$`,
replace `$2 - $1`:

```text
Artist - Title.mp3 → Title - Artist.mp3
```

**Turn "(1)" into "_1".** Regular expression on, search `\s*\((\d+)\)$`, replace
`_$1`:

```text
report (1).txt → report_1.txt
```

**A group followed by a digit.** Write `${1}` when text that could be part of a
group name follows. Regular expression on, search `(\d+)`, replace `${1}0`:

```text
track 7.mp3 → track 70.mp3
```

**Give everything the same name and number it.** Switch "Replace the whole
name" on with an empty "Search for" (an empty search always matches),
Replace with `holiday`:

```text
IMG_0001.jpg → holiday.jpg
```

**Also change the extension.** Switch "Include the extension" on, Search for
`txt`, Replace with `md`; matching ignores case:

```text
notes.TXT → notes.md
```

### Photos and music

**Photos by date taken.** Name mask `[=media.date_taken:Y-M-D h.m.s]` (also the
preset "Sample: photos by date taken"), for a photo taken on 2024-05-06 at
07:08:09:

```text
IMG_0412.jpg → 2024-05-06 07.08.09.jpg
```

**Music as "track - title".** Name mask `[=media.track:2] - [=media.title]`
(the preset "Sample: music as track - title"):

```text
a.flac → 03 - Morning.flac
```

### Several steps

**Clean up in two steps.** Step 1: Search for ` `, Replace with `_`. Add a
step ("Add step") and set its "Case of the name" to
"Lower case". The second step works on the result of the first:

```text
My Photo.JPG → my_photo.JPG
```

### Rhai expressions

An expression in `[=…]` has the file's properties and `counter`, `index` and
`original` available (see [Expressions](#expressions) and
[SCRIPTING.md](SCRIPTING.md)).

**Counter padded by an expression.** Name mask `[=pad_left(counter, 4, '0')]_[N]`
with Counter start 7:

```text
holiday.jpg → 0007_holiday.jpg
```

**Date in a format of your own.** Name mask `[=format(modified, "%Y%m%d")]_[N]`:

```text
report.pdf → 20231114_report.pdf
```

**Mark big files.** Name mask `[=if size > 1048576 { "big_" } else { "" }][N]`:

```text
a.jpg (2 MiB) → big_a.jpg
b.jpg (10 bytes) → b.jpg
```

**Alternate two labels.** Name mask `[=["a", "b"][index % 2]]-[N]`:

```text
a.jpg → a-a.jpg
b.jpg → b-b.jpg
c.jpg → a-c.jpg
```

**Upper-case the name but keep the extension.** The expression `name` is the
whole file name including the extension, so take the part before it with
`stem()`. Name mask `[=stem(name).to_upper()]`:

```text
Report Final.pdf → REPORT FINAL.pdf
```

**Original name with a suffix.** Name mask `[=stem(original)]_copy`:

```text
photo.jpg → photo_copy.jpg
```

### Scripts

A script runs after all steps and returns the new name. Put it on the Script
page.

**Number the files with as many digits as the count needs, upper-case the
extension.** For ten files `f0.jpg` … `f9.jpg`:

```rhai
let base = stem(name);
let suffix = if ext == () { "" } else { "." + ext.to_upper() };
base + "_" + pad_left(index + 1, count.to_string().len(), '0') + suffix
```

```text
f0.jpg → f0_01.JPG
f9.jpg → f9_10.JPG
```

**Upper-case everything.**

```rhai
name.to_upper()
```

```text
photo.jpg → PHOTO.JPG
```

**Rename only big files, leave the rest alone.** A script that returns nothing
(`()`) keeps the name; an `if` without `else` does that:

```rhai
if size > 1048576 { stem(name) + " (large)." + ext }
```

```text
movie.mp4 (2 MiB) → movie (large).mp4
note.txt (10 bytes) → note.txt
```

**Date prefix.**

```rhai
format(modified, "%Y-%m-%d") + " " + name
```

```text
report.pdf → 2023-11-14 report.pdf
```

**Remove a fixed phrase.** String methods such as `replace` and `trim` change
a variable in place, so copy the name into a variable first:

```rhai
let n = name;
n.replace("copy of ", "");
n.trim();
n
```

```text
copy of notes.txt → notes.txt
```

**Keep only the last word.**

```rhai
let words = stem(name).split(" ");
words[words.len() - 1] + "." + ext
```

```text
final report.txt → report.txt
```

The eight sample scripts that a new installation starts with are listed in
[SCRIPTING.md](SCRIPTING.md#samples).

### Presets

Once a set of steps works, save it with the save button next to "Preset" and
load it by name later. A preset is stored in the configuration file; this
one has a single step:

```toml
[[rename.presets]]
name = "Photos"

[[rename.presets.steps]]
mask = "[YYYY]-[M]-[D]_[C]"
counter_start = 1
counter_step = 1
counter_digits = 3
```

```text
IMG_0412.jpg → 2023-11-14_001.jpg
IMG_0413.jpg → 2023-11-14_002.jpg
```

## Presets and scripts

The configuration file keeps named presets and scripts:

```toml
[[rename.scripts]]
name = "Shout"
source = 'name.to_upper()'

[[rename.presets]]
name = "Photos"
script_name = "Shout"            # or an inline script = '…'

[[rename.presets.steps]]
mask = "[Y][M][D]_[C]"
counter_start = 1
counter_step = 1
counter_digits = 3
case = "keep"                    # keep, lower, upper, title
```

A step also has `extension_mask`, `extension_mode` (`preserve`, `rename`),
`search`, `replace`, `regex`, `case_sensitive`, `substitute`, `first_only`
(default false) and `search_extension`. `<Default>` is the built-in preset that changes nothing.

## Result list and undo

After a rename, **Results…** shows one line `old name → new name` for each item
(the new name relative to the item's folder, `sub/new.txt`), and the list can be
copied. **Undo** takes back the last batch, with the same checks as a rename. It
also removes the folders the batch created, if they are still empty; a folder
that has new content in the meantime is kept and named. After the tool is
closed, **Undo last multi-rename** does the same.
