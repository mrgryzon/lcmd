# Skins

A skin changes how lcmd looks: colours, corners and borders, spacing, fonts,
icons and pictures. It never changes the layout: it does not show, hide or move
anything. Choose one in **Preferences > Appearance > Skin**:

- **Follow desktop** (the default) takes the look of the desktop: on KDE
  Plasma and Dux (DankMaterialShell) its colours, fonts and shape, on Windows the
  exact accent colour (and on Windows 11 its fonts, corners and icons), elsewhere what
  GTK and libadwaita follow by themselves (light or dark, the accent colour,
  fonts and icons). See [Follow desktop](#follow-desktop).
- **Adwaita** is the plain GNOME look.
- The [built-in skins](#the-built-in-skins).
- Your own skins, listed by name.

The settings below "Skin" that say **From the skin** follow it. Any other value
of a setting (colour scheme, accent colour, mark colour, fonts, icon themes,
layout density) wins over the skin, one setting at a time.

## Follow desktop

Preferences says under "Skin" what is followed at the moment. The files of the
desktop are only read; a change of them is shown at once, and so is a file that
appears later. Every setting below "Skin" still wins.

On **GNOME** there is nothing to read: libadwaita follows it. On a desktop not
named here lcmd looks like plain Adwaita.

### KDE Plasma

Used when `XDG_CURRENT_DESKTOP` contains `KDE`.

| What | Read from |
|---|---|
| Colours | `kdeglobals` (`~/.config`, its `kdedefaults/`, `/etc/xdg`): the groups `Colors:Window`, `Colors:View`, `Colors:Header`, `Colors:Selection` and `WM` |
| Colours that `kdeglobals` lacks | the file of `General/ColorScheme` in `color-schemes/`; Breeze Light and Breeze Dark are built in |
| Accent | `General/AccentColor`, else the selection colour |
| Font of the viewer and the terminal | `General/fixed` (the family; sizes stay GTK's). The interface font reaches GTK already |
| Icons | `Icons/Theme`, when installed. Breeze is taken in the variant that fits a light or dark scheme (`breeze`, `breeze-dark`), as Plasma repaints its icons and GTK does not |

A Plasma colour scheme is light or dark, by its window colour, and lcmd follows
that. The corner radius (5 px) and spacing are Breeze's and fixed. If Plasma
is set to colour GTK programs too ("ColorizeAdwaita"), the result is the same.
Without any of these files lcmd takes Breeze Light, Plasma's default.

### Dux

Used on other desktops while the shell runs (its socket `dms-*.sock`, before
version 2.0 `danklinux-*.sock`, in `$XDG_RUNTIME_DIR`) and its colour file can
be read. Files left behind by a removed shell are not used.

| What | Read from |
|---|---|
| Colours | `~/.cache/dms/dms-colors.json` (before version 2.0: `~/.cache/DankMaterialShell/`), mapped to the surfaces as the shell's own GTK style sheet does |
| Light or dark | the desktop's preference; where it states none, `mode` of the colour file |
| Fonts | `dms-typography.json`: `fontFamily` for file lists, path and status bar, `monoFontFamily` for viewer and terminal; only installed families, at GTK's sizes (`fontWeight` and `fontScale` are not used) |
| Corner radius | on niri, `geometry-corner-radius` of `~/.config/niri/dms/layout.kdl` |

Marked files use the accent. In a monochrome palette, where the accent is a
grey that marks could not be told by, they use the first coloured one of the
palette's `tertiary`, `secondary` and `error` colours.

The files are private to the shell and may change. A file that cannot be used
is named under "Problems in the skin", and lcmd looks like plain Adwaita.

### Windows

libadwaita follows light and dark, high contrast and the nearest of its nine
accent colours by itself. "Follow desktop" adds:

| What | Read from |
|---|---|
| Accent | the exact one, with the shades Windows' own programs use: `AccentPalette` in `HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Explorer\Accent`. Buttons and selections take a darker shade with white text in light mode, a lighter one with black text in dark mode, as Windows 11's controls do |
| Fonts (Windows 11) | "Segoe UI Variable Text" for file lists, path and status bar; "Cascadia Mono" for viewer and terminal; only when installed, at GTK's sizes |
| Corners (Windows 11) | 4 px for buttons and fields, 6 px for dialogs, menus, cards and the window (Windows' own windows have 8 px) |
| Icons (Windows 11) | Microsoft's [Fluent UI System Icons](https://github.com/microsoft/fluentui-system-icons), which come with lcmd, in the toolbar, menus, buttons and window controls, chosen as Explorer's for the same action. The few without a counterpart stay Adwaita's. File and folder icons are not touched |

Windows 10 gets the accent only. An **Interface icons** theme you choose
replaces the Windows icons. A skin with `base = "desktop"` gets them too; its
own icons win over them, and so does a theme it names under `[icon_themes]`.
The colours of the window and the lists stay
libadwaita's; Mica, native window buttons and snap layouts are not offered. In
high contrast nothing is taken from Windows. There is no file to watch: a new
accent is read when libadwaita's accent or light and dark change, and when an
lcmd window becomes active.

The colour chosen in Windows' Settings is not always the colour its programs
fill with: for many colours, very light and very dark ones above all, Windows
makes the shades from an adjusted one. lcmd uses the same shades.

### In the Flatpak

The files are read from your real home folder (or `HOST_XDG_CONFIG_HOME` and
the like), not from the sandbox. Colour schemes installed for the whole system
and `/etc/xdg` cannot be seen; Plasma writes the colours of the chosen scheme
into `kdeglobals`, which is enough. The socket of Dux cannot be
seen either, so the shell is taken to run when the desktop is one it runs on
(niri, Hyprland, Sway, labwc, MangoWC, Scroll, Miracle) and its colour file is
there. If you removed the shell and keep its old colours that way, choose
"Adwaita".

## A first skin in three lines

A skin is a folder in the `skins` folder beside lcmd's configuration files
(`~/.config/lcmd/skins/` on Linux; in a portable copy, `lcmd-data/skins/`).
**Open skins folder** in Preferences creates and shows it. Make a folder there,
for example `sand`, with a file `skin.toml`:

```toml
accent = "#b5480f"
[light]
window_bg = "#f4ecd8"
```

Choose "sand" as the skin. Every time you save the file, lcmd shows the change.
This skin has colours for light only, so it sets the light colour scheme; add a
`[dark]` table and it follows light and dark.

Every part is optional. A folder with only `accent = "#e66100"`, or only a
`skin.css`, is a complete skin. Without `name` the skin is called like its
folder.

## Adding and removing skins

A skin someone else made is added with **Add skin…** in **Preferences >
Appearance** (also in the command palette; a shortcut can be set under
Keyboard). Choose an archive (ZIP, or TAR, also compressed with gzip, bzip2, xz
or Zstandard) or a folder. It holds one skin, with its `skin.toml` or
`skin.css` at the top or in the only folder there.

lcmd reads it, then says what it holds (colours, pictures, icons, a style
sheet), what is left out and what is wrong with it. **Add** installs it, and
uses it at once unless you untick **Use it now**. When you have a skin of that name, **Replace** removes the
old one and **Keep both** adds a number to the name of the new folder.

Only these files are taken: `skin.toml`, `skin.css`, licence and readme texts
(`LICENSE`, `COPYING`, `README`, `AUTHORS`, `NOTICE`, `CREDITS`, plain, `.txt`
or `.md`), PNG, JPEG and SVG pictures, and `icons/index.theme`. Other files,
hidden files and links are left out and named; no file is made executable. A
skin is refused as a whole when a name leads out of its folder, when two names
differ only in upper and lower case, when the archive has a password, when its
`skin.toml` cannot be read as TOML, or when it holds more than 2000 files and
folders, more than 50 MiB, or folders more than 16 deep.

The folder in `skins` is named after the skin, without what Windows does not
allow in a name.

**Remove skin…** removes one of your own: its folder is moved to the trash
(deleted when **Move deletions to Trash** is off), and when it was in use lcmd follows the
desktop again. The built-in skins cannot be removed.

### Sharing yours

Compress the skin's folder, for example to `sand.zip`, and send that. Give the
skin a `name` in `skin.toml`, and add a `LICENSE` file that says what others may
do with it, also with the pictures and icons; use only ones you may pass on.
Leave out what is not part of the skin (editor files, the sources of pictures).

## The built-in skins

| Name | `base` | Light and dark | What it looks like |
|---|---|---|---|
| Ledger | `"ledger"` | both | An account book: ruled columns, green ink, marked files in red, compact, square corners, a fixed-width font in the lists, icons of its own for files |
| Linen | `"linen"` | both | Warm paper and warm charcoal with softer contrast than Adwaita, icons of its own for files |
| Blossom | `"blossom"` | both | Japanese cherry blossom as a woodblock print: blossom white, sumi ink and plum crimson by day, an indigo night with a moon by night, a flowering branch in a corner of the lists, icons of its own |
| Pixels | `"pixels"` | dark only | An old handheld game: indigo and coral, square pixel buttons, a night scene in a corner of the lists, pixel-art icons |
| Pitch black | `"pitch"` | dark only | Black window, lists, menus and dialogs, told apart by grey lines; for OLED screens |

A skin that is dark only sets the colour scheme to dark, unless **Color
scheme** says otherwise. Ledger sets the list font to the system's
"Monospace"; a font you choose under **Fonts**, or "System default" there, wins
over it. On Windows, where "Monospace" stands for Courier New, a skin that says
it gets "Cascadia Mono", or "Consolas" where that is missing.

### Changing a built-in skin

A built-in skin can be the start of your own: name it as `base` and write only
what you want different. This is Ledger with another accent and with regular
spacing:

```toml
name = "My ledger"
base = "ledger"
accent = "#7a3db8"

[shape]
density = "regular"
```

`accent` and `mark` at the top replace those of the base in light and in dark.
The base brings its pictures, icons and style sheet along.

## The keys of skin.toml

At the top:

| Key | Meaning |
|---|---|
| `name` | The name shown in Preferences |
| `base` | A skin that gives what this one leaves out: the folder name of another skin of yours, a [built-in one](#the-built-in-skins), `"desktop"` or `"adwaita"`. Skins based on each other in a loop, or a chain of more than 8, are reported |
| `accent` | The accent colour in light and in dark |
| `mark` | The colour of marked files in light and in dark |

```toml
name = "Harbour"
base = "desktop"
accent = "#1f7a8c"
mark = "#8c1f5a"

[light]
window_bg = "#e8eef4"
view_bg = "#fbfdff"
headerbar_bg = "#cfdbe8"
sidebar_bg = "#dbe5ef"
window_fg = "#1c2a38"
success = "#2a7a3b"

[dark]
window_bg = "#14222e"
accent = "#4cc2d9"
mark = "#e58ab8"

[shape]
radius = 4
border = 1
density = "compact"

[fonts]
file_list = "Noto Sans 11"
viewer = "DejaVu Sans Mono"
terminal = "DejaVu Sans Mono 11"
interface = "Noto Sans 10"

[icon_themes]
files = "Papirus"
interface = "Adwaita"
```

### Colours: `[light]` and `[dark]`

Write a colour as `"#rgb"`, `"#rrggbb"`, `"rgb(r, g, b)"`, or, for text, with
transparency as `"#rrggbbaa"` or `"rgba(r, g, b, 0.8)"`. Backgrounds and fills
are opaque.

| Key | What it colours |
|---|---|
| `window_bg`, `window_fg` | The window and its text |
| `view_bg`, `view_fg` | The file lists, the viewer, the terminal, text fields |
| `headerbar_bg`, `headerbar_fg` | The header bar |
| `sidebar_bg`, `sidebar_fg` | Sidebars, such as the sections of Preferences |
| `secondary_sidebar_bg`, `secondary_sidebar_fg` | A second sidebar |
| `card_bg`, `card_fg` | Cards and the lists of Preferences |
| `popover_bg`, `popover_fg` | Menus and popovers |
| `dialog_bg`, `dialog_fg` | Dialogs |
| `overview_bg`, `overview_fg` | The tab overview |
| `thumbnail_bg`, `thumbnail_fg` | Thumbnails of tabs |
| `accent`, `accent_fg`, `accent_text` | Selections and suggested buttons; the text on them; accented text such as marks and links |
| `destructive`, `destructive_fg`, `destructive_text` | The same for buttons that delete |
| `success`, `success_fg`, `success_text` | The same for success |
| `warning`, `warning_fg`, `warning_text` | The same for warnings |
| `error`, `error_fg`, `error_text` | The same for errors |
| `mark` | Marked files |

### Derived colours

A colour you leave out follows from a related one that you give, so that a
skin with two colours does not leave a grey sidebar in a blue window:

- `window_bg` and `view_bg` follow from each other, and every other background
  follows from `window_bg`.
- `secondary_sidebar_bg` follows from `sidebar_bg`.
- The text of a surface is `window_fg`, or libadwaita's text colour, made
  readable on that surface.
- `accent_fg` is white or black, whichever reads better on `accent`;
  `accent_text` is `accent`, made readable on the backgrounds. The same holds
  for `destructive`, `success`, `warning` and `error`.
- When you change the backgrounds, the text colours of success, warning and
  error (and the system's accent) are adjusted to stay readable on them.

A colour with nothing to follow from stays libadwaita's.

### Contrast

Text has to reach a contrast of 4.5:1 against what it is drawn on (WCAG 2). A
text colour that misses it, yours included, is moved towards black or white
until it passes, and Preferences says which colour was corrected and to what.

### `[shape]`

| Key | Values |
|---|---|
| `radius` | Corner radius in pixels, 0 to 24 |
| `border` | Border of buttons, fields, cards and popovers in pixels, 0 to 4 |
| `density` | `"regular"` or `"compact"` |

### `[fonts]` and `[icon_themes]`

`file_list`, `viewer`, `terminal` (the terminal and the command line) and
`interface` (path and status bars) are a font family, optionally followed by a
size in points. `files` and `interface` of `[icon_themes]` are the folder names
of installed icon themes.

## Pictures: `[images]`

A skin can put pictures behind the window, the header bar and the file lists,
and give buttons a shape of their own. The pictures are files in the skin's
folder (PNG, JPEG or SVG; subfolders are fine):

```toml
name = "Night"

[dark]
window_bg = "#1d1a2b"
view_bg = "#14121f"
accent = "#8c6cff"

[images]
window = { file = "dots.svg", place = "tile" }
file_list = "sky.jpg"
file_list_veil = 0.7
headerbar = { file = "moon.svg", place = "top-right" }
button = "button.svg"
button_hover = "button-hover.svg"
button_pressed = "button-pressed.svg"
button_edges = 10

[images.light]
file_list = "clouds.jpg"
```

`[images]` applies to light and to dark; `[images.light]` and `[images.dark]`
say otherwise for one of them, key by key. Pictures do not set the colour
scheme: only colour tables do.

| Key | Meaning |
|---|---|
| `window` | Behind the whole window, where nothing else paints: header, path bars, status bars, function keys, Preferences and the other pages in the window |
| `headerbar` | Behind the header bar |
| `file_list` | Behind the lists of each panel, in every view; it does not scroll with them |
| `window_veil`, `headerbar_veil`, `file_list_veil` | How strongly the surface's colour is laid over the picture, 0 to 1. Without the key 0.6 (window, header bar) and 0.8 (file lists) |
| `button`, `button_hover`, `button_pressed` | The shape of buttons; the last two only with `button` |
| `button_edges` | The width in pixels of the border of the button pictures that is not stretched, 0 to 64 (6 without the key) |

A picture is a file name, or `{ file = "...", place = "..." }` with `place`
`"cover"` (scaled to cover the area, the default), `"tile"` (repeated at its
own size) or a corner: `"top-left"`, `"top-right"`, `"bottom-left"`,
`"bottom-right"` (once, at its own size). Buttons take a file name only.

A tiled pattern, `dots.svg`:

```xml
<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48">
  <circle cx="12" cy="12" r="7" fill="#d2547a"/>
  <circle cx="36" cy="36" r="7" fill="#3b7dd8"/>
</svg>
```

### The veil

Names have to stay readable, so lcmd looks at the lightest and darkest areas
of each picture and computes the weakest veil under which text reaches 4.5:1
on all of them: the text of names, also under the cursor, for the file lists,
and the text of the window and header bar for theirs. A weaker veil is raised
to it, and Preferences says so when you wrote the value. Single specks of a
few pixels are not counted, and neither are the dimmed names of hidden files
or colours that rules of your own give to names.

The colour of marked files is the skin's (or the theme's) accent, which often
just reaches 4.5:1 on the plain list; a veil strong enough for it would hide
the picture. So lcmd makes that colour lighter or darker until it reads on the
veiled picture. A mark colour you choose in Preferences is kept, and the veil
is raised for it instead.

### Buttons

The corners and edges of a button picture, `button_edges` wide, keep their
size; the rest is stretched. Ordinary buttons (also in dialogs), the toolbar,
the menu buttons and the function keys get the picture. Flat, round, suggested
(blue) and destructive (red) buttons, links, window controls, column headers
and the buttons of number fields keep their usual look. Without
`button_hover` or `button_pressed` the normal picture is brightened or
darkened; a disabled button fades, and the focus outline stays. The text on
the buttons takes a colour that reads on the picture; if none does, the button
pictures are not used.

A button picture, 48 x 32 pixels with `button_edges = 10`:

```xml
<svg xmlns="http://www.w3.org/2000/svg" width="48" height="32">
  <rect x="1" y="1" width="46" height="30" rx="8" fill="#5b4a9e"
        stroke="#b9a7ff" stroke-width="2"/>
</svg>
```

### What a picture may be

The kind of a file is told by its content, and its size is read from its
header before anything draws it. A picture that fails is left out with a
message; the rest of the skin stays. A file has to lie in the skin's folder
once symbolic links are followed.

| Used for | File | Pixels |
|---|---|---|
| Backgrounds, and pictures `skin.css` loads | 8 MiB (SVG 512 KiB) | 16 million, at most 8192 per side |
| Buttons | 1 MiB (SVG 256 KiB) | at most 512 x 512 |
| Icons | 256 KiB | at most 1024 x 1024 |

Backgrounds larger than 2560 pixels are scaled down once.

An SVG must be complete in itself: no DOCTYPE or entities, no processing
instructions, no `href` or `url()` to anything but an element of the same file
(no `data:` either), no `<image>`, `<script>`, `<foreignObject>` or
`<marker>`, no backslashes in styles, UTF-8 only, and at most 32 `<use>`
elements. The root states a size (`width` and `height`, or a `viewBox`).
Drawing programs may add a DOCTYPE or embed pictures when saving; save as
plain SVG.

## Icons: `icons/`

A folder `icons` in the skin's folder is an icon theme for interface and file
icons. In its simplest form it holds SVG or PNG files named after the icons
they replace:

```
night/
  skin.toml
  icons/
    folder.svg                  folders in the file lists
    text-x-generic.svg          text files
    go-up-symbolic.svg          the "Parent folder" button
    view-refresh-symbolic.svg   the "Refresh" button
```

A file is `<name>.svg` or `<name>.png`, where the name is that of the
freedesktop icon (`folder`, `image-x-generic`, `edit-copy-symbolic`, ...).
Names ending in `-symbolic` are recoloured like the system's. Every icon the
folder lacks comes from the theme of `[icon_themes]`, else from the system's.
A symbolic icon can be a single shape in any colour:

```xml
<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
  <path d="M8 1L15 9H11V15H5V9H1Z" fill="#222222"/>
</svg>
```

Subfolders are read. An `index.theme` as in any icon theme may describe them
(its `Directories` with `Size`, `MinSize`, `MaxSize`, `Scale` and `Type`);
then only those folders count, and its `Inherits` is not used. At most 400
icons and 4 MiB together are read.

The settings **File icons** and **Interface icons** win: any value but "From
the skin" leaves the skin's icons out, for files or for the interface. On
Windows, "Windows file icons" still shows the shell's icons.

In the high contrast mode of the system, pictures and the skin's icons are not
shown.

## skin.css

For what the keys cannot express, put a GTK style sheet `skin.css` beside
`skin.toml`. It is applied above the colours of the skin.

```css
.panel-status {
  font-style: italic;
}
@define-color headerbar_border_color #1f7a8c;
```

Limits:

- **No promise of compatibility.** The style classes and the widgets of lcmd
  and of GTK change between versions, and a `skin.css` can stop working.
- It must not load anything from outside the skin's folder: `@import` is
  refused, and `url()` takes only a relative path to a file inside the folder
  (symbolic links are followed first), to a picture within the limits above.
  Backslashes are allowed only inside
  quotes and comments.
- What shows a state stays: the hidden cursor of the inactive panel, marks,
  drop targets, the focus outline and fields with an error are applied above
  `skin.css`. A `.marked` rule of yours can add to the look of marked files
  (weight, background); their colour is `mark` of `skin.toml`. Your settings in
  Preferences are applied above `skin.css` too.
- The files are limited to 64 KiB (`skin.toml`) and 256 KiB (`skin.css`).

In the high contrast mode of the system the colours of a skin and its
`skin.css` are switched off, as are its pictures and icons.

## Troubleshooting

- **Preferences > Appearance** lists what is wrong with the chosen skin under
  "Problems in the skin". A mistake leaves out only the part it is in.
- *The skin is not listed*: it has to be a folder directly in `skins/`, not
  named `desktop`, `adwaita` or like a built-in skin (`ledger`, `linen`,
  `blossom`, `pixels`, `pitch`) and not starting with a dot. Open Preferences
  again after creating it.
- *A picture does not show*: its problem is named in Preferences; in high
  contrast none is shown.
- *The picture is barely visible*: the veil has to be strong where the picture
  is as light or dark as the text. Darken a picture for the dark style, or
  lighten it for the light one.
- *A colour has no effect*: check the setting of the same thing in Preferences;
  anything but "From the skin" wins.
- *The skin changes only one of light and dark*: give both tables, or neither
  and only `accent`.
- *"is not used: …"* about `skin.css`: the whole style sheet is left out until
  the reason is gone.
- To get back to the usual look, choose **Adwaita**. If
  a `skin.css` makes Preferences unusable, close lcmd and set
  `skin = "adwaita"` under `[appearance]` in `desktop.toml`.
