# Writing a plugin

A plugin adds something to lcmd without being part of it: it is a program of its
own that lcmd starts and talks to. A plugin can add **types of archives**: files
that open like folders, and that it may also create and change, **file systems**:
kinds of servers or places that open in a panel like a network location,
**viewers**: what the viewer shows of files lcmd cannot read,
**fields**: properties of files to show in columns, like the content plugins (WDX)
of Total Commander, and **commands**: actions on the marked files.

This page is about writing one. How lcmd and a plugin talk to each other, every
key of the manifest and every message are in the
[specification](PLUGIN_PROTOCOL.md). For turning plugins on see
[Plugins](guide/plugins.md) in the user guide.

## Where plugins go

A plugin is the folder `<plugins>/<id>/` with a file `plugin.toml`. The name of
the folder is the `id` of the manifest.

| lcmd | The user's plugin folder |
|---|---|
| Linux packages, AppImage | `~/.local/share/lcmd/plugins` (`$XDG_DATA_HOME/lcmd/plugins`) |
| Flatpak | `~/.var/app/io.github.mrgryzon.lcmd/data/lcmd/plugins` |
| Windows | `%APPDATA%\lcmd\plugins` |
| Portable | `plugins` in the `lcmd-data` folder |

**Open plugin folder** on the Plugins page of Preferences creates it and shows
it in the panel. A package may also install plugins for all users into the
system's folders ([which](PLUGIN_PROTOCOL.md#folder-and-manifest)).

**Flatpak:** the plugin runs inside the sandbox of lcmd. It sees what lcmd sees
(your home folder, removable drives, the network), not the programs installed on
the host. The GNOME runtime has Python 3; a plugin in a compiled language must
be built for the runtime.

## Plugins from the releases

[GitHub Releases](https://github.com/mrgryzon/lcmd/releases) have these archives. They are
not part of the packages of lcmd, and every plugin is off until you turn it on.

| Archive | What to do with it |
|---|---|
| `lcmd-plugin-imap-<version>.zip` | Unpack into the plugin folder: [IMAP mailboxes](#a-real-one-imap-mailboxes). |
| `lcmd-plugin-examples-<lcmd version>.zip` | Unpack into the plugin folder: the short examples below, and the source of the Rust one. |
| `lcmd-plugin-totalcmd-<version>-<linux or windows>-x86_64.zip` | Unpack anywhere else and run its program: [Total Commander plugins](#total-commander-plugins). |

The first two have a folder per plugin, named by its id. After unpacking, choose **Look
for plugins again** in Preferences > Plugins. Python plugins need Python 3.

## The manifest

```toml
id = "org.example.txtar"
name = "Text archives"
version = "1.0"
author = "The lcmd authors"
description = "Opens txtar files (several files in one text file) like folders."
protocol = 1

[program]
interpreter = "python3"
file = "txtar.py"

[[provides]]
kind = "archive"
type = "txtar"
label = "Text archive"
suffixes = [".txtar"]
can = ["create", "add", "delete", "rename"]
```

`name`, `description` and the label of a type can be given in other languages
(`names`, `descriptions`, `labels`). lcmd reads the manifest without starting
the program.

## A plugin in Python

The example opens [txtar](https://pkg.go.dev/golang.org/x/tools/txtar) files: a
comment followed by files, each after a line `-- name --`. It is in
[`plugins/examples/txtar-python`](../plugins/examples/txtar-python), and the
tests run it.

1. Make the folder `<plugins>/org.example.txtar/` with the manifest above.
2. Copy [`plugins/python/lcmd_plugin.py`](../plugins/python/lcmd_plugin.py)
   into it: the helper that does the protocol (standard library only).
3. Copy [`txtar.py`](../plugins/examples/txtar-python/txtar.py) into it. The
   whole of it that matters:

   ```python
   class Txtar(lcmd_plugin.ArchivePlugin):
       id = "org.example.txtar"      # as in plugin.toml
       version = "1.0"

       def list(self, archive, folder):
           with archive.open() as file:
               for name, start, size in files(file):
                   name = name.decode("utf-8", "surrogateescape")
                   yield lcmd_plugin.member(name, "%d:%d" % (start, size), size)

       def read(self, archive, member):
           start, size = (int(part) for part in member.split(":"))
           with archive.open() as file:
               file.seek(start)
               while size > 0:
                   data = file.read(min(size, 65536))
                   if not data:
                       raise lcmd_plugin.Error("invalid_data", "The archive has changed.")
                   size -= len(data)
                   yield data


   lcmd_plugin.serve(Txtar())
   ```

4. In Preferences > Plugins choose **Look for plugins again** and turn the plugin
   on. A `.txtar` file now opens with Enter.

`list` yields the members, each with an id of the plugin's choice and its exact
size; `read` yields the bytes of one. `archive.open()` works wherever the
archive is: on disk, inside another archive or on a server.

### Creating and changing archives

With `can` in the manifest lcmd offers the type in the **Pack** dialog (`create`) and lets the user
copy files into an archive (`add`), delete and rename in it. For all of that there is one method,
`write`: it writes a whole new archive to `changes.output`, from the old one (`archive`, or
`None`) and the changes. In short, for a format that is read into a dict:

```python
def write(self, archive, changes):
    members = self.load(archive.path) if archive else {}
    for change in changes:
        if change["change"] == "delete":
            del members[change["id"]]
        elif change["change"] == "rename":
            members[change["id"]].name = change["to"]
        elif not change.get("folder"):
            members.pop(change.get("id"), None)      # the one it replaces
            self.add(members, change["name"], change["path"])
    self.save(members, changes.output)
```

- **Never write to the archive itself.** lcmd checks the new file (it lists it and compares) and then
  puts it in the place of the old one. An error, a crash or Cancel leaves the old one as it was.
- A library that can only change an archive in place gets a copy:
  `shutil.copyfile(archive.path, changes.output)`, then change that.
- Close all files before you return, or Windows cannot put the new archive in its place.
- Call `changes.progress(done)` with the bytes added, at least every few seconds.
- What the format cannot store is an error `unsupported` with a sentence for the user; the example
  refuses empty folders so.
- With `encrypts = true` the user can choose a password: when `changes.encrypt` is set, encrypt with
  `changes.password()`. `levels = [0, 9, 5]` lets them choose `changes.level`.

The details are under [`archive.write`](PLUGIN_PROTOCOL.md#archivewrite).

## The same plugin in Rust

The helper is the crate [`crates/lcmd-plugin`](../crates/lcmd-plugin); the
example is in
[`crates/lcmd-plugin/examples/txtar`](../crates/lcmd-plugin/examples/txtar).

1. Implement `Archives` (`list` sends the members, `read` sends one file, `write` writes a new or
   changed archive) and
   `Plugin` (`info` repeats the manifest; `call` hands the requests to
   `archive::call`), then call `lcmd_plugin::serve` in `main`.
2. Build it: `cargo build --release -p lcmd-plugin --example txtar`.
3. Make the folder `<plugins>/org.example.txtar-rust/` with the built program
   `target/release/examples/txtar` and the example's `plugin.toml`.
4. Look for plugins again and turn it on.

The crate is not published: depend on it by its path or Git repository.

## A file system in Python

The example shows a folder of the computer as a place of its own. It lists and
reads files, and changes them when the place is not read only. It is in
[`plugins/examples/folder-python`](../plugins/examples/folder-python), and the
tests run it. Its manifest says in `can` what it is able to do, and has a form
with a folder chooser and a box:

```toml
[[provides]]
kind = "filesystem"
scheme = "folder"
label = "Folder"
can = [
  "write", "atomic_write", "append", "ranges", "create_folder", "remove",
  "remove_folder", "rename", "move", "copy", "set_modified", "set_mode", "space",
]

[[provides.fields]]
key = "folder"
type = "text"
label = "Folder"
required = true
browse = "folder"

[[provides.fields]]
key = "read_only"
type = "bool"
label = "Read only"
default = true
```

The program lists a folder, describes one entry and reads a file
([`folder.py`](../plugins/examples/folder-python/folder.py)); simplified:

```python
class Folder(lcmd_plugin.FileSystemPlugin):
    id = "org.example.folder"  # as in plugin.toml
    version = "1.1"

    def list(self, target):
        for item in os.scandir(path_of(target)):
            yield entry_of(item.path)

    def stat(self, target):
        return entry_of(path_of(target))

    def read(self, target, offset, length):
        with open(path_of(target), "rb") as file:
            file.seek(offset)
            yield from blocks(file, length)


lcmd_plugin.serve(Folder())
```

`target.names` is the path as a list of names, and `target.settings` what the
user entered in the form. The other methods (`write`, `create_folder`, `remove`,
`rename`, `copy`, `set`, `space`) change the place.

The file in the repository also shows what a real file system has to do:

- **Stay inside.** `path_of` takes one name at a time, refuses `..` and, on
  Windows, names that mean something else there, and follows no link. Links and
  special files are left out.
- **Check what the user chose.** `can` is fixed in the manifest, so the plugin
  itself refuses every change of a place that is read only. It allows changes
  only when the box is unticked: a place saved without the box stays read only.
- **Never leave half a file.** With `atomic_write` in `can`, contents go into a
  temporary file that then takes the name.
- **Say what happened** with the error codes of the protocol (`not_found`,
  `already_exists`, `permission_denied`, `no_space`).

Install it like the archive example (folder `<plugins>/org.example.folder/` with
`plugin.toml`, `folder.py` and `lcmd_plugin.py`), turn it on, then add a place
under **Network locations**. A file system without `fields` needs no saving: it
is listed in Places as it is.

lcmd offers only what `can` says. `remove` is for files; folders
need `remove_folder` as well. Where deleting only marks a file or moves it
aside, say so with `remove_note`, which lcmd then shows before deleting. Answer
with the error code that says what happened (`permission_denied`, `not_found`,
...); your sentence is shown with it. `connect` is the only request in
which a plugin may ask the user something (`target.request.password` and
`target.request.ask`); lcmd keeps the password, and the answers whose choice has
`remember`, so the plugin stores neither on disk. What the user answered without
it holds for this time only: keep it in memory while the program runs, or a later
request has to ask again and fails.

## Fields of files in Python

A `metadata` plugin reads properties of files. The user can show them in custom
columns, sort by them, use them in multi-rename and see them in Properties. The
manifest names the files and the fields
([`plugins/examples/text-python`](../plugins/examples/text-python), which the
tests run):

```toml
[[provides]]
kind = "metadata"
id = "stats"
name = "Text"
suffixes = [".txt", ".md", ".log", ".csv"]
mime_types = ["text/plain", "text/markdown"]

[[provides.fields]]
id = "lines"
label = "Lines"
type = "number"
```

The program answers with the values of the fields it is asked for, by id:

```python
class Text(lcmd_plugin.MetadataPlugin):
    id = "org.example.text"  # as in plugin.toml
    version = "1.0"

    def read(self, file, fields):
        with file.open() as data:
            content = data.read()
        return {"lines": content.count(b"\n")}


lcmd_plugin.serve(Text())
```

Leave out what a file does not have. `file.provider` says which table of the
manifest is asked, `file.folder` whether it is a folder (only with
`folders = true`). Reading happens in the background and only for the rows that
need it; lcmd remembers the values until the file changes. For a slow field call
`file.request.progress({})` now and then and `file.request.check_cancelled()` in
long loops. Set `requests = "one"` in the manifest if the plugin cannot take
several files at once.

A template that is one field, such as `{entry["plugin.org.example.text.stats.lines"]}`,
is written as its type says (sizes, dates and durations as elsewhere in lcmd, a
number with its `unit`). The column editor offers such a template for every
field under **Ready-made**.

In Rust implement `lcmd_plugin::metadata::Metadata` and hand the requests to
`lcmd_plugin::metadata::call`; see the example in the documentation of that
module.

## Commands in Python

The example [`plugins/examples/lines-python`](../plugins/examples/lines-python)
adds two commands, "Count lines" and "List as Markdown". Each is a table of the
manifest:

```toml
[[provides]]
kind = "command"
id = "count"
title = "Count lines"
description = "Counts the lines of the marked files."
for = "files"
```

`for` says what must be marked or focused (`files`, `folders`, `any` or `none`),
and lcmd offers the command only then; `suffixes` and `mime_types` narrow it to
some files, `local = true` to files on this computer. The program gets what is
marked and answers with what lcmd should do:

```python
class Lines(lcmd_plugin.CommandPlugin):
    id = "org.example.lines"  # as in plugin.toml
    version = "1.0"

    def run(self, command):
        count = 0
        for number, item in enumerate(command.items):
            command.request.progress(number, len(command.items), item.name)
            with item.open() as file:
                while data := file.read(65536):
                    command.request.check_cancelled()
                    count += data.count(b"\n")
        return {"message": "Lines: %d" % count}


lcmd_plugin.serve(Lines())
```

`item.path` is set for a local file; `item.open()` also reads one that has no
path, such as a member of an archive. The answer may show a `message` or a longer
`text`, read folders again (`refresh`), `open` a folder and `select` names in it.
While the command runs it is a job of lcmd with your progress and a **Cancel**
button, and it may ask with `command.request.password` and
`command.request.ask`. A `shortcut` in the manifest is only a proposal: the
user assigns shortcuts. In Rust, implement `Commands` and hand the requests to
`command::call`
([`command.rs`](../crates/lcmd-plugin/src/command.rs) has an example). Every key
and member is in [Commands](PLUGIN_PROTOCOL.md#commands).

## Viewers

A `viewer` plugin adds a view to the viewer and Quick View for the files its
manifest names. It gives either pictures, which can be thumbnails too, or text,
Markdown, keys and values or a table; lcmd draws them. The examples, which the
tests run:

- [`plugins/examples/qoi-python`](../plugins/examples/qoi-python): pictures in
  the QOI format,
- [`plugins/examples/sqlite-python`](../plugins/examples/sqlite-python): the
  tables of an SQLite database.

```toml
[[provides]]
kind = "viewer"
id = "tables"
name = "Tables"
suffixes = [".sqlite", ".sqlite3"]
gives = ["table"]
```

A plugin that gives pictures has `picture`, any other has `show`:

```python
class Tables(lcmd_plugin.ViewerPlugin):
    id = "org.example.sqlite"  # as in plugin.toml
    version = "1.0"

    def show(self, file):
        with file.open() as data:
            header = data.read(100)
        return lcmd_plugin.rows([("Header", header[:16]), ("Bytes", file.size)])


lcmd_plugin.serve(Tables())
```

`show` returns `text`, `markdown`, `rows` or `table` of `lcmd_plugin`, one of
those the manifest lists in `gives`. `picture(file, max_edge)` returns
`lcmd_plugin.picture(width, height, data)`, with the pixels as bytes or as an
iterable of pieces, so a large one need not be in memory at once.

Read with `file.open()`: `file.path` is `None` for a file inside an archive. A
program that needs a path gets a copy that the plugin makes, as the SQLite
example does. lcmd cancels a request as soon as the user moves on, so call
`file.request.check_cancelled()` in long loops, and `file.request.progress()`
when nothing is sent for a while.

In Rust implement `lcmd_plugin::viewer::Viewer` and hand the requests to
`lcmd_plugin::viewer::call`; see the example in the documentation of that
module. The limits and every member of the requests are in
[Viewers](PLUGIN_PROTOCOL.md#viewers).

[`plugins/examples/notebook-python`](../plugins/examples/notebook-python) is a
viewer and a source of fields in one program, for Jupyter notebooks. It gives
Markdown made from a file that cannot be trusted, and its texts are also in
Polish: `names` and `labels` in the manifest, and in the program the `language`
of the handshake.

## Forms, settings and passwords

A plugin never draws anything: it describes fields, and lcmd shows them, checks
them and keeps the answers. There are three places for them:

| Where | Declared in | When the user sees it |
|---|---|---|
| Connection form of a file system | `[[provides.fields]]` | In **Network locations**, for each saved place. |
| Settings page of the plugin | `[settings]` in the manifest | **Preferences > Plugins**, the plugin, **Settings…**. The plugin is not started for it, and it may be off. |
| Form before a command | the `form` method, while the command runs | When the plugin asks. |

A field has a `type` (`text`, `number`, `choice`, `choices`, `bool`, `secret`)
and optional keys such as `help`, `browse = "folder"`, `show_if`,
`default_when`, `format = "date"`, `suggest` and `group`. All of them and what
lcmd checks are in [Forms](PLUGIN_PROTOCOL.md#forms). lcmd checks what a field
says (required, range, the choices, dates). The plugin checks the rest: it shows
its form again with `errors` at fields, or, for a connection, names the `field`
in its error.

```toml
[settings]

[[settings.fields]]
key = "quality"
type = "number"
label = "Quality for JPEG and WebP (default)"
default = 85
min = 1
max = 100
```

The values of the settings page come with every request: `request.settings` in
Python, `request.settings()` in Rust. A form before a command, from
[`resize.py`](../plugins/examples/resize-python/resize.py), shortened:

```python
answers = command.request.form(
    "resize",
    [{"key": "edge", "type": "number", "label": "Longest side (pixels)",
      "default": 1600, "min": 16, "max": 20000, "required": True},
     {"key": "target", "type": "text", "browse": "folder", "label": "Save in",
      "required": True}],
    ok="Resize",
)
```

Cancel in the form ends the command; let the error pass. In Rust it is
`request.form(&FormParams { ... })`, with the types in `lcmd_plugin::form`.

### Passwords

A password is a `secret` field, never a setting you store yourself.

- **A connection form** may have several. The **first** `secret` of the form is
  the connection's own password, the one `password` gives without `field`; ask
  for any other with `field`. Changing the order of the fields in a later
  version changes which saved password is which, so keep it.
- **The settings page** may have one, such as the key of a service: ask with
  `setting`. lcmd answers from what is saved and never opens a dialog; without
  it you get `password_required`, so say where to enter it.
- **A command** gets the password of the place it was started in with `of`.

```python
request.password(field="proxy_password")
request.password(setting="api_key")
request.password(of="folder")
```

### Older versions of lcmd

The forms came with lcmd 1.0.0-beta.3. The `hello` of the handshake then has the feature
`forms` (`request.features` in Python), and the helpers refuse to send the new
parameters without it, because an older lcmd (1.0.0-beta.1 or beta.2) would
ignore them and hand over another password. What such a version does with a
newer plugin:

- `[settings]` and new keys of fields are ignored: there is no settings page,
  and fields are plain. Give defaults in your program too.
- `form` is answered with `unknown_method`: use defaults, or say that the
  command needs lcmd 1.0.0-beta.3.
- A connection form with a `choices` field or a second `secret` makes it
  **refuse the whole plugin**. Use them only if your plugin needs lcmd
  1.0.0-beta.3.
- A hidden `required` field is asked for all the same, and `default_when` is
  unknown: do not combine `required` with `show_if`, and do not give a `default`
  that is wrong for one of the cases.

## Total Commander plugins

[`plugins/totalcmd`](../plugins/totalcmd) is a larger example in Rust, and useful
as it is: it opens and packs archives with the packer plugins (WCX) of Total
Commander on Windows, and with those of Double Commander on Linux, where it also
runs plugins for Windows through Wine. File system plugins (WFX) become places, the
fields of content plugins (WDX) properties of files. Its
[README](../plugins/totalcmd/README.md) says how to get or build it and install
such a plugin. As a sample it shows

- how to call a C library from a plugin, with `unsafe` in one small module,
- a library that must be used by one thread only, and requests that wait for it,
- the manifest keys `check`, `local_path` and `ordered`, passwords and cancelling,
- a file system whose questions come up at any time, although lcmd answers them only
  while it connects,
- tests with the real plugin host.

## A real one: IMAP mailboxes

[`plugins/examples/imap-python`](../plugins/examples/imap-python) is a longer
sample that is useful as it is: a mailbox on an IMAP server as folders, messages
that can be copied in and marked as deleted, and a command that searches on the
server. Its [README](../plugins/examples/imap-python/README.md) says how to
install it and what it does not do. It shows what the short examples leave out:
a form, a command's form whose result opens as a folder, a settings page, the
password question, a question about an unknown certificate, a connection kept between requests, long
listings in parts, cancelling a blocking call, names that stay the same from one
place to another, and input that cannot be trusted.

## Which sample shows what

| Sample | Shows |
|---|---|
| [`txtar-python`](../plugins/examples/txtar-python), [Rust](../crates/lcmd-plugin/examples/txtar) | An archive type that lists, reads, creates and changes archives. |
| [`folder-python`](../plugins/examples/folder-python) | A file system with everything `can` offers, a folder chooser, a box that is on by default, a field at fault. |
| [`text-python`](../plugins/examples/text-python) | Fields of files (columns). |
| [`lines-python`](../plugins/examples/lines-python) | Commands on the marked files, with progress, a result and a proposed shortcut. |
| [`resize-python`](../plugins/examples/resize-python) | A form before a command (fields that are shown only when needed, a wrong value at its field), a settings page, folders read again, a library that may be missing (Pillow). |
| [`qoi-python`](../plugins/examples/qoi-python) | A viewer for pictures, with thumbnails and a signature. |
| [`sqlite-python`](../plugins/examples/sqlite-python) | A viewer that gives a table. |
| [`notebook-python`](../plugins/examples/notebook-python) | A viewer that gives Markdown and fields for the same files; texts in two languages; untrusted JSON. |
| [`imap-python`](../plugins/examples/imap-python) | A file system on a server: password, a question about a certificate, settings, a group "Advanced", a default that follows another field, a command whose form (date, suggestions) opens a folder. |
| [`totalcmd`](../plugins/totalcmd) | Rust with a C library: `check`, `local_path`, `ordered`, passwords of archives. |

None of the short samples shows encrypted archives and their passwords
(`encrypts`) or properties of folders (`folders = true`); `totalcmd` has both.
No sample at all shows a field of type `choices` or with `lines`, several
passwords in one connection form (`field`), a password on the settings page
(`setting`), a viewer that gives coloured text or rows of keys and values, or a
command that moves the cursor to a file (`select`). The
[specification](PLUGIN_PROTOCOL.md) describes them.

## Testing and finding faults

- **Standard output belongs to the protocol.** Write to standard error
  (`eprintln!`; in Python `print` already goes there). lcmd keeps the last lines
  and shows them on the Plugins page when the plugin fails; the error page of a
  panel shows the last one.
- The Plugins page says why a plugin cannot be used: a fault of the manifest, a
  missing program or interpreter, or repeated crashes (**Try again** starts it
  anew). An error in a panel or a job names the plugin.
- After a change of the program, the running one goes on until it is idle. Turn
  the plugin off and on, which stops it. After a change of the manifest choose
  **Look for plugins again**.
- To test without clicking, send the plugin frames yourself: the
  [specification](PLUGIN_PROTOCOL.md#handshake) has the bytes of the handshake.
  lcmd's own tests of the examples are in `crates/lcmd-plugin/tests/examples.rs`.
- Test with a damaged file, an empty one, one with names that are not UTF-8 and
  one that is large: list in parts, and check for cancelling in long loops.

## Limits

lcmd ends a plugin that breaks a rule of the protocol, waits a limited time for
its answers and treats everything it returns as untrusted, like the contents of
any archive. See
[Time limits, cancelling and restarts](PLUGIN_PROTOCOL.md#time-limits-cancelling-and-restarts)
and [Limits](PLUGIN_PROTOCOL.md#limits).

Plugins run with all rights of the user. lcmd does not check them: say what your
plugin does, and start other programs or use the network only when the user
would expect it.
