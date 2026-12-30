# The viewer and Quick View

The viewer (**F3**) shows the file under the cursor as text, hex, a picture, a
rendered Markdown document or a list of details about it. Quick View
(**Ctrl+Q**) shows the same things in the other panel while you move the cursor.

![The viewer (F3)](../screenshots/viewer.png)

- [Opening the viewer and Quick View](#opening-the-viewer-and-quick-view)
- [Keys](#keys)
- [Views](#views)
- [Next and previous file](#next-and-previous-file)
- [Searching and going to an offset](#searching-and-going-to-an-offset)
- [Selecting and copying](#selecting-and-copying)
- [Text](#text)
- [Formatted JSON and XML](#formatted-json-and-xml)
- [Markdown preview](#markdown-preview)
- [Pictures](#pictures)
- [Metadata](#metadata)

## Opening the viewer and Quick View

To view a file, put the cursor on it and press **F3**. It also works on files in
archives, disk images and remote folders. The viewer fills the main window;
Preferences > Windows > "Open the viewer (F3)" opens it in a window of its own
instead. Close it with **Esc**.

To switch Quick View on or off, press **Ctrl+Q**. The panel opposite the active
one then previews whatever is under the cursor. Press **Tab** to put the focus
into the preview, to scroll it, select text or use the viewer keys. A folder
shows its details (number of files, total size, free space), and so does a
binary file. The line above the preview names the file and has a button that
closes Quick View.

A file in an archive or on a server is read into a temporary copy, at most
10 MiB of it by default (see
[Archives](archives.md)). The status line says when only the first part is
shown.

While a local file is shown, lcmd follows its changes. It reads the file again
and keeps your place; at the end of a growing log you stay at the end. A deleted
or moved file stays on screen under a banner. Files in archives and on servers
are not followed.

On Windows the viewer does not hold the file open, so that the folders above it
can be renamed. It looks for changes once a second, and of a deleted or moved
file only what is already on screen can be seen.

## Keys

| Key | What it does |
|---|---|
| **Esc**, **F10**, **Q** | Close the viewer (**F3** too, while the search field is empty) |
| **1**, **2**, **3**, **4** | Text, Hex, Preview, Metadata |
| **5** | Formatted view of JSON or XML; for other files the first view of a plugin |
| **6**, **7** | Further views of plugins |
| **N** or **Alt+Page Down** | Next file |
| **P** or **Alt+Page Up** | Previous file |
| **Up**, **Down**, **Page Up**, **Page Down** | Scroll |
| **Home**, **End** | Start, end of the file |
| **Left**, **Right** | Scroll sideways (when lines are not wrapped); **Shift+wheel** does too |
| **W** | Wrap long lines on or off |
| **S** | Choose the syntax colouring |
| **F** | Picture: fit to the window or original size |
| **F11** | Picture: full screen |
| **Ctrl+F** | Search |
| **F3**, **Shift+F3** | Find next, previous |
| **Ctrl+G** | Go to an offset, choose the encoding |
| **Ctrl+A** | Select all |
| **Ctrl+C**, **Ctrl+Insert** | Copy |
| **Menu**, **Shift+F10** | Menu with Copy and Select all |

Searching, **Ctrl+G**, **S**, the menus and full screen work in the viewer only,
not in Quick View. The keys for the next and previous file, the Formatted view
and full screen can be changed in Preferences > Keyboard. The other keys are
fixed. Letters and digits do not act while you type in a field.

## Views

| View | Key | Shows |
|---|---|---|
| Text | **1** | The file as text |
| Hex | **2** | Offset, 16 bytes and their ASCII characters in each row |
| Preview | **3** | A picture, or a rendered Markdown document; only for files that have one |
| Metadata | **4** | Details about the file |
| Formatted | **5** | Re-indented JSON, JSONC and XML |
| Views of plugins | **5** to **7** | What a [viewer plugin](plugins.md#what-the-viewer-shows) makes of the file |

The viewer opens text as text, binary files as hex and pictures as a picture.
Other files with a preview, Markdown included, open as text first. Quick View
shows binary files as Metadata instead of hex.

Hex reads only what is on screen, so files of any size scroll smoothly. Text
loads more lines as you scroll.

### The view of each file type

When you choose a view yourself (a button or the keys **1** to **5**), lcmd
remembers it for the file's extension and uses it for the next such file, also
after a restart. So `.json` files can always open formatted and `.dat` files as
hex.

- The viewer and Quick View remember separately.
- Choosing the view the file would open with anyway forgets the entry.
- Upper and lower case count as the same; `.tar.gz` and similar count as one
  extension. Files without an extension are not remembered, but stepping from
  one file to the next keeps Hex, Metadata or Formatted.
- A file that cannot be shown in the remembered view opens as usual, and the
  entry stays. Quick View never shows the text of a certificate or key on its
  own. Full screen neither uses nor changes the entries.
- About 200 extensions are kept in each place (`state.toml`); the one used
  longest ago is dropped.

Preferences > Windows has "Remember the view for each file type" (on by
default; off, nothing is used or changed) and "Forget all".

## Next and previous file

Press **N** (or **Alt+Page Down**) for the next file and **P** (or **Alt+Page
Up**) for the previous one, or use the toolbar buttons. You do not leave the
viewer. In Quick View the keys work while the preview has the focus.

- The order is the panel's order, with its sorting, filter and hidden files.
  Folders are skipped.
- When files are marked, only the marked ones are shown.
- At the first or last file the viewer says so and stays.
- The panel's cursor follows, so closing the viewer leaves it on the last file.

A file opened on its own, for example from a search, has no next or previous
file.

## Searching and going to an offset

Press **Ctrl+F** and type. **Enter** or **F3** finds the next match,
**Shift+Enter** or **Shift+F3** the previous one. The search goes round the
file: after the last match it goes on from the top, and before the first one
from the end, and says so. "No match found" means the whole file has none. Hex
view searches the bytes.

Press **Ctrl+G** to go to an offset in the file, as a decimal number or as
`0x…`.

## Selecting and copying

This works in the viewer, and in Quick View while it has the focus. **Ctrl+A**
selects the whole text of the file, **Ctrl+C** copies.

A part of the text can be selected across lines, blocks and table cells:

- Drag with the mouse; at an edge the view scrolls on. **Shift+click** selects
  from the last click to here, a double click selects a word, a triple click a
  line.
- **Shift** with the arrows, **Page Up**, **Page Down**, **Home** and **End**
  moves the end of the selection from the last click, or from the top line in
  view if you have not clicked. **Ctrl+Shift** with **Left** and **Right** goes
  by words, with **Home** and **End** to the start and end of the file.

A selection made this way is also pasted with the middle mouse button (up to
1 MiB). A click in the content, another view or another file removes it.

What is copied:

| View | Copied |
|---|---|
| Text, Formatted | The text as shown, in the file's encoding, without line numbers and without breaks from wrapping |
| Markdown preview | The visible text, with list markers and tabs between table cells |
| Hex | The hex dump of the whole file, or of the selected part |
| Metadata, tables of plugins | One row per line, tabs between the columns |

Up to 64 MiB of text, or the hex dump of up to 16 MiB of a file, can be copied.
Beyond that nothing is copied, and the status line says so.

## Text

**Encoding.** It is detected automatically. To choose another one, press
**Ctrl+G** and pick it from the list (UTF-8, UTF-16, Windows, ISO, KOI8 and
East Asian code pages).

**Long lines** scroll sideways. Press **W** to wrap them to the width of the
window (also Preferences > Windows > "Wrap long lines in the viewer"). A line
that is not wrapped is cut at 64 KiB.

**Syntax colours** are chosen from the file name, the first line and the content
type. They cover configuration files (INI, TOML, JSON, YAML, `.desktop` and
others), scripts and source code, HTML, XML, CSS, Markdown, diffs, logs, CSV and
TSV (one colour per column), subtitles and more. In the source of an e-mail
message (`.eml`, and the files of a Maildir) header names and values, quoted
lines, the signature and the borders between parts stand out. Press **S** to choose another syntax or "Plain
text" for the current file.

Preferences > Windows has "Color text by syntax in the viewer" (on by default)
and "Largest file with syntax colors (MiB)" (32 by default). A bigger file is
shown without colours unless you choose its syntax by hand.

**Log files** are recognised by name (also rotated ones such as `app.log.1`),
by being under `/var/log`, or by their first line. Times, levels, addresses and
similar parts are coloured. The colour codes that programs write into logs (as
in `boot.log`) are not shown as characters: the text keeps its red, green,
yellow, blue, cyan (as blue) or magenta, and searching and copying use the text
you see. The Hex view shows the bytes.

**Compressed files.** A single compressed file with text in it (`app.log.1.gz`,
`.bz2`, `.xz`, `.zst`) shows that text, up to the preview size of archive files
(10 MiB by default). Hex and Metadata show the compressed file itself, and
**Enter** in the panel still opens it as an archive. A file whose data needs
more than 192 MiB of memory to unpack (as from `xz --lzma2=dict=256MiB`) is not
shown. Compressed TAR files are archives.

**Messages saved by Outlook** (`.msg`, `.oft`) show their header and text; Hex and
Metadata show the file itself. For the attachments, open the message like a folder
with **Ctrl+Page Down** ([E-mail messages](archives.md#e-mail-messages)).

## Formatted JSON and XML

A JSON, JSONC or XML file has a **Formatted** button next to Text (key **5**).
It re-indents a minified or badly indented file. The order of keys, comments,
CDATA sections and mixed text in XML stay as they are. A broken or truncated
file is shown as far as it goes.

The formatted text is coloured and searched as shown. Text shows the raw file,
and Hex and going to an offset use the bytes of the file. A file bigger than the
size limit of syntax colours is formatted up to that limit. TOML, YAML and INI
files have no such view.

## Markdown preview

Press **3** to see a Markdown file as a document: headings, emphasis, lists,
task lists, quotes, tables, code, links and footnotes. You can select text in it
and copy code blocks with the button on them.

- HTML in the document is shown as text and never run. Comments are left out.
  Nothing is loaded from the network.
- Pictures are loaded only from the folder of a local document or below it, by
  a relative path. Other pictures, and all pictures of documents in archives and
  on servers, show their alternative text and "picture not loaded".
- A link shows its target in a tooltip. Links to `#heading` jump there. Web and
  mail addresses open in the default program on a click or **Enter** (**Tab**
  steps through the links). Other links only show their target in the status
  line.
- Searching and going to an offset switch to the Text view at the same place.
- Limits: the first 4 MiB of a file (less if the size limit of syntax colours is
  lower), 20 000 blocks, 64 nested quotes or lists, 16 table columns and 20 000
  cells. The preview says what it leaves out.

## Pictures

The viewer, Quick View, full screen and thumbnails show PNG, JPEG, GIF, WebP,
AVIF, JPEG XL, SVG, TIFF, BMP and ICO files, also inside archives and disk
images. The content of a file decides, not its name. WebP, AVIF, JPEG XL, BMP and
ICO need nothing installed. Of an animation only the first frame is shown, of an
icon or cursor (CUR) file the largest picture with the most colours.

A large picture is fitted to the view; a small one is not enlarged. Press **F**
to switch to the original size and back. The toolbar has buttons to zoom out,
fit, zoom in (up to 800 %) and rotate. Preferences > Windows > "Show images in
the viewer" sets whether pictures open fitted or in original size.

- **Photos stand upright.** The orientation noted by a phone or camera in a
  JPEG, TIFF, WebP or AVIF file is applied everywhere; Rotate turns on from
  there. An AVIF file with its own turn or mirroring follows that. Metadata
  lists the size as stored, with the orientation.
- **SVG** drawings stay sharp when you zoom in. Text and Formatted show their
  source. A drawing loads no other files and no web addresses.
- **HEIC** (photos of many phones) needs a decoder that lcmd does not include,
  for patent reasons. lcmd uses the system's one if there is one (Debian and
  Ubuntu: `heif-gdk-pixbuf`; Arch: `libheif`). Without it the file says so, and
  its metadata can still be viewed. The AppImage and the Windows version use
  only the decoders they come with, so they show no HEIC pictures.
- Limits for WebP, AVIF, JPEG XL, BMP and ICO: 64 MiB per file and 100
  megapixels.

### Full screen

Press **F11** (or the button next to Rotate, or the picture's right-click menu)
to see only the picture, on black. The keys for the next and previous file step
from picture to picture, which makes a slideshow by hand (there is no timer).
**F** switches to the original size. **Esc** or **F11** goes back to the viewer.

## Metadata

Press **4** for details about the file: size, type, dates and permissions, then
what the content says, for example about pictures, audio, video, programs, disc
and disk images, and certificates and keys (with their validity dates). The
details can be selected. See also [Properties](files.md#properties). To open a
file in another application instead, see
[Opening a file in another application](files.md#opening-a-file-in-another-application).

### Certificates and keys

For certificates and keys, this view (key **4**, and Quick View, which opens
certificate files in it) shows:

| File | Shown |
|---|---|
| X.509 certificates, PEM or DER (`.pem`, `.crt`, `.cer`, `.der`, `.ca-bundle`; chains and bundles, the leaf first) | Each certificate |
| PKCS#7 bundles (`.p7b`, `.p7c`) | Each certificate |
| PKCS#12 (`.p12`, `.pfx`) | Without the password, only what is stored unencrypted: the integrity algorithm, which parts are encrypted, the number of keys, and certificates in unencrypted parts |
| Certificate requests (`.csr`) | The request |
| Revocation lists (`.crl`) | A summary |
| Private and public keys (`.key`) | Type, size and whether it is encrypted; never the key itself |

Each certificate starts with its status ("Valid", "Valid, expires in N days"
under 30 days, "Expired on …", "Not valid yet …"), then its common name,
alternative names, issuer and validity dates (UTC), then subject, serial number,
key type and size, signature algorithm, CA or end entity, key usages and the
SHA-256 and SHA-1 fingerprints. Only the dates are checked, not the chain of
trust or the signature. "Self-signed" means that issuer and subject are the same
name.
