# The plugin protocol

The specification of how lcmd and a plugin talk to each other: enough to write
a plugin in any language without reading lcmd's code. Protocol version **1**.

A plugin is a separate program in a folder of its own, with a manifest
(`plugin.toml`). lcmd starts it when it is first needed and exchanges frames
with it over the plugin's standard input and output. One process serves many
requests, several at the same time, and is stopped when it has been idle for a
while.

"Must" and "must not" are rules: lcmd ends a plugin that breaks one, and every
request it was working on fails. lcmd never starts a plugin the user has not
turned on (Preferences > Plugins). Version 1 may still change until a release of
lcmd has plugins. [PLUGINS.md](PLUGINS.md) shows how to write one.

Helpers do all of this for Rust (the crate `crates/lcmd-plugin`) and Python
(`plugins/python/lcmd_plugin.py`, one file, standard library only).

- [Folder and manifest](#folder-and-manifest)
- [The process](#the-process)
- [Frames](#frames)
- [Messages](#messages)
- [Data streams and credit](#data-streams-and-credit)
- [Handshake](#handshake)
- [Methods of a plugin](#methods-of-a-plugin)
- [Methods of lcmd](#methods-of-lcmd)
- [Forms](#forms)
- [Archive types](#archive-types)
- [File systems](#file-systems)
- [Metadata](#metadata)
- [Commands](#commands)
- [Viewers](#viewers)
- [Errors](#errors)
- [Time limits, cancelling and restarts](#time-limits-cancelling-and-restarts)
- [Limits](#limits)
- [Versions](#versions)
- [Reserved names](#reserved-names)

## Folder and manifest

A plugin is the folder `<plugins>/<id>/` with a file `plugin.toml`. lcmd looks
in the user's plugin folder first, then in those of the system; of two plugins
with the same id the first one found counts, so a user's copy hides the
system's, even when the user's copy is broken.

| System | User | System |
|---|---|---|
| Linux | `$XDG_DATA_HOME/lcmd/plugins` (`~/.local/share/lcmd/plugins`) | `lcmd/plugins` in each folder of `$XDG_DATA_DIRS` (`/usr/local/share`, `/usr/share`) |
| Flatpak | `~/.var/app/io.github.mrgryzon.lcmd/data/lcmd/plugins` | as on Linux, inside the sandbox |
| Windows | `%APPDATA%\lcmd\plugins` | `share\lcmd\plugins` in the installation folder |

In portable mode the user's folder is `plugins` in the `lcmd-data` folder.

```toml
id = "org.example.notes"
name = "Notes"
version = "1.2.0"
author = "Ann Example"        # optional
description = "Counts notes." # optional
protocol = 1

[names]                       # optional: the name in other languages
pl = "Notatki"
pt-BR = "Notas"

[descriptions]                # optional: the description in other languages
pl = "Liczy notatki."

[program]
interpreter = "python3"       # optional; without it, `file` is started itself
file = "notes.py"             # inside the plugin's folder
args = ["--quiet"]            # optional

[program.windows]             # optional: replaces [program] on Windows
file = "bin/notes.exe"

[[provides]]                  # what the plugin adds to lcmd
kind = "archive"              # see "Archive types"
type = "notebook"
label = "Notebook"
suffixes = [".notebook"]
```

| Key | Rule |
|---|---|
| `id` | 1 to 64 characters of `a-z`, `0-9`, `-`, `_` and `.`; starts with a letter or digit, does not end with a dot, has no two dots in a row, is not a name Windows reserves (`con`, `nul`, `com1`, …, also before a dot). Equals the name of the folder. |
| `name` | 1 to 100 characters, no control characters. |
| `version` | 1 to 32 characters of `A-Z`, `a-z`, `0-9`, `.`, `+`, `-`. |
| `protocol` | The protocol version the plugin speaks: `1`. |
| `names` | Language tag (`pl`, `pt-BR`) to name, at most 200. |
| `author` | Optional: who wrote it. As `name`. |
| `description` | Optional: what it does, 1 to 500 characters, no control characters. |
| `descriptions` | Optional: the description in other languages, as `names`. |
| `program.file` | A relative path with `/` between folders. Not absolute, no `..`, `.` or empty parts, no `\` or `:`. The file must exist in the plugin's folder; a symbolic link that leads out of the folder is refused. On Unix it needs the execute permission unless an interpreter runs it. `.bat` and `.cmd` files are refused, as they run in a shell. |
| `program.interpreter` | `python3` is the only one. lcmd finds it in the absolute folders of `PATH` (on Windows `python3.exe`, `python.exe`, then `py -3`; not the programs of the Microsoft Store that only offer to install Python), never in the current folder. |
| `program.args` | At most 32 arguments of at most 1024 bytes, passed as they are. No shell is involved: nothing is expanded. |
| `program.linux`, `program.windows` | A whole program (`file`, `interpreter`, `args`) that replaces `[program]` on that system. `[program]` may be left out when the systems the plugin supports have their own. |
| `provides` | At most 64 tables, each with a `kind` (characters as in `id`); the other keys belong to the kind ([archive types](#archive-types), [file systems](#file-systems), [metadata](#metadata), [commands](#commands), [viewers](#viewers)). |

A table `[settings]` gives the plugin a [settings page](#settings).

The file is UTF-8 TOML of at most 64 KiB. Unknown keys are ignored. A plugin
whose manifest breaks a rule is listed with the reason and never started.

## The process

lcmd starts the program directly, with

- the plugin's folder as current folder,
- the user's environment (inside an AppImage without the variables that point
  at lcmd's bundled libraries),
- standard input and output connected to lcmd (on Unix as sockets: use the
  descriptors you were given; opening `/dev/stdout` anew does not work),
- standard error connected to lcmd, which keeps its last lines and shows them
  when something goes wrong. Write anything there, in UTF-8; it is no part of
  the protocol.

**Nothing but frames may go to standard output.** A stray `print` breaks the
protocol and ends the plugin. Flush the output after each frame. On Windows
switch both streams to binary.
Programs you start must not inherit standard input and output: they would take
frames meant for you, or add text of their own.

**The end of standard input means: stop.** A plugin must then exit by itself,
soon. That is how lcmd stops an idle plugin, and what a plugin sees when lcmd
is closed or crashes. A plugin still running about two seconds later is killed,
together with the programs it started.

## Frames

Both directions carry a sequence of frames, with nothing between them:

| Offset | Size | Field |
|---|---|---|
| 0 | 4 | length of the payload in bytes, unsigned, little endian (header not counted) |
| 4 | 1 | kind |
| 5 | 4 | request id, unsigned, little endian |
| 9 | length | payload |

| Kind | Name | Payload |
|---|---|---|
| 1 | message | one JSON object in UTF-8, at most 1 MiB (1,048,576 bytes) |
| 2 | data | 1 byte to 256 KiB (262,144 bytes) of a data stream |
| 3 | end of data | empty; the data stream is complete |

Check the length before you allocate memory for the payload. Another kind, a
longer payload, an empty data frame or an end frame with a payload breaks the
protocol.

**Request ids.** Everything about one request, in both directions, carries its
id. The side that asks picks it: lcmd uses 1 to 2147483647 (`0x7FFFFFFF`), a
plugin 2147483648 (`0x80000000`) to 4294967295. 0 is never used. An id must not
be used again while its request is open; lcmd counts upwards and wraps around
after the last one.

## Messages

A message is a JSON object with a `type`. Unknown members of an object are
ignored. An unknown `type`, a missing member or a value of the wrong type breaks
the protocol. The order of the members does not matter.

| `type` | Members | Meaning |
|---|---|---|
| `request` | `method` (string), `params` (any, default `null`), `for` (number) | Opens a request. `for` is required in requests of a plugin and names the request of lcmd it needs this for. |
| `partial` | `result` (any) | A part of the answer; any number of them, before `result`. For long lists. The message must not be longer than 256 KiB and costs credit, see below. |
| `result` | `result` (any, default `null`) | The answer. Closes the request. |
| `error` | `code` (string), `message` (string), `field` (string, optional: [a field at fault](#a-field-at-fault)) | The request failed. Closes the request. |
| `progress` | `done`, `total` (numbers), `message` (string), all optional | How far the work is, in units of the plugin's choice. Only the last one counts. Also just says "still working". |
| `cancel` | – | From the side that asked: the answer is no longer needed. |
| `credit` | `bytes` (number, 1 to 4294967295) | From the side that reads a data stream: this much more may be sent. |

Each request gets exactly one `result` or `error`, whatever happens, also after
a `cancel`. After it nothing more may be sent for that id by the side that
answered.

Messages cross on the way: a `cancel`, a `credit`, data or an end of data for a
request you have just answered is not an error. Ignore it.

Requests are independent. Answer them in any order; a long one must not keep
the others waiting. lcmd has at most 32 requests open with a plugin. A plugin may
answer with the error `busy` when it cannot take one more. A plugin must not
have more than 16 requests of its own open.

## Data streams and credit

Bytes of files travel in data frames, not in JSON. A request can carry one
stream in each direction: from the side that asked (the *input*) and from the
side that answers (the *output*). Each method says which it uses. A stream is any
number of data frames and one end frame; frame boundaries mean nothing.

The frames of one request arrive in the order they were sent. A method can
therefore describe its data in a `partial` message first and send the data after
it.

The output must be complete (its end frame sent) before `result`. With `error`
the rest of the output is not sent. A request without output data needs no end
frame.

So that a slow reader does not fill the memory of either side or block other
requests, each stream has a **credit**: the number of bytes that may still be
sent.

- Each stream of each request starts with 1 MiB (1,048,576 bytes).
- A data frame costs the length of its payload. A `partial` message costs the
  length of its payload too, from the credit of the output. Everything else is
  free.
- A side must not send what its credit does not cover. It waits for `credit`,
  while the other requests go on.
- The reader gives credit back with `credit` once it has used up what it
  received; at the latest when 512 KiB (524,288 bytes) have been used and not
  given back. (So the sender always gets room for a whole frame.)
- Credit never exceeds 4294967295 bytes.

A `cancel` ends the wait: whoever is cancelled stops waiting for credit.

## Handshake

The first frame is a request of lcmd with id 1 and the method `hello`. The
plugin must not send anything before it, and only the answer to it until it is
answered.

| Parameter | Meaning |
|---|---|
| `protocols` | The protocol versions lcmd speaks: `[1]`. |
| `language` | The language of lcmd's interface, such as `en`, `pl` or `pt_BR`; texts for the user should be in it. |
| `lcmd_version` | For example `0.6.0`. |
| `plugin_id` | The `id` of the manifest lcmd started. |
| `features` | Optional: what lcmd offers beyond the first shape of version 1. `"forms"`: see [Forms](#forms). Missing means none. |

The result:

| Member | Meaning |
|---|---|
| `protocol` | The version the plugin chose from `protocols`; the one in its manifest. |
| `id`, `version` | As in the manifest. |
| `provides` | The kinds of the manifest's `provides`, in any order: `["archive"]`; `[]` when it has none. |

If anything differs from the manifest, lcmd ends the plugin and says what
differs; it does not try again until the plugin was changed. A plugin that does
not speak any version in `protocols` answers with the error
`unsupported_version`.

For the manifest `id = "org.example.echo"`, `version = "1.0"`, `protocol = 1`
without `provides`, lcmd sends

```json lcmd-to-plugin
{"type":"request","method":"hello","params":{"protocols":[1],"language":"en","lcmd_version":"0.6.0","plugin_id":"org.example.echo"}}
```

which is 132 (`0x84`) bytes long, so the frame is these 141 bytes:

```hex lcmd-to-plugin
84 00 00 00 01 01 00 00 00 7b 22 74 79 70 65 22
3a 22 72 65 71 75 65 73 74 22 2c 22 6d 65 74 68
6f 64 22 3a 22 68 65 6c 6c 6f 22 2c 22 70 61 72
61 6d 73 22 3a 7b 22 70 72 6f 74 6f 63 6f 6c 73
22 3a 5b 31 5d 2c 22 6c 61 6e 67 75 61 67 65 22
3a 22 65 6e 22 2c 22 6c 63 6d 64 5f 76 65 72 73
69 6f 6e 22 3a 22 30 2e 36 2e 30 22 2c 22 70 6c
75 67 69 6e 5f 69 64 22 3a 22 6f 72 67 2e 65 78
61 6d 70 6c 65 2e 65 63 68 6f 22 7d 7d
```

This is the handshake without `features`. An lcmd that has [forms](#forms) sends, for example:

```json hello features
{"type":"request","method":"hello","params":{"protocols":[1],"language":"en","lcmd_version":"1.0.0-beta.3","plugin_id":"org.example.echo","features":["forms"]}}
```

The plugin answers

```json plugin-to-lcmd
{"type":"result","result":{"protocol":1,"id":"org.example.echo","version":"1.0","provides":[]}}
```

```hex plugin-to-lcmd
5f 00 00 00 01 01 00 00 00 7b 22 74 79 70 65 22
3a 22 72 65 73 75 6c 74 22 2c 22 72 65 73 75 6c
74 22 3a 7b 22 70 72 6f 74 6f 63 6f 6c 22 3a 31
2c 22 69 64 22 3a 22 6f 72 67 2e 65 78 61 6d 70
6c 65 2e 65 63 68 6f 22 2c 22 76 65 72 73 69 6f
6e 22 3a 22 31 2e 30 22 2c 22 70 72 6f 76 69 64
65 73 22 3a 5b 5d 7d 7d
```

## Methods of a plugin

Version 1 has two methods besides `hello`. They test the connection; the
helpers answer them by themselves, and a plugin written without a helper should
too. A plugin answers any other method it does not know with the error
`unknown_method`.

**`echo`** – params: any value. The result is the same value.

**`stream`** – params: `{"size": 1000000}`. The output is `size` bytes, byte
number *i* (from 0) being *i* mod 251. The result is `{"size": 1000000}`.

## Methods of lcmd

What a plugin may ask while it works on a request (`for`). Any other method is
answered with `unknown_method` (`params` may be left out where all parameters are
optional), and one that lcmd does not offer for this
request with `unsupported`.

**`password`** – asks the user, or takes a password lcmd knows already.

| Parameter | Meaning |
|---|---|
| `prompt` | Optional text: what the password is for, in the user's language. |
| `wrong` | `true` when the last password was refused. Default `false`. |
| `key` | Optional text of at most 200 bytes: which password, when a place of a file system needs several (one for each server it lists). |
| `field`, `setting`, `of` | Optional, only with the feature `forms`: [passwords of forms](#passwords-of-forms). |

Result: `{"password": "secret"}`. When the user closes the dialog: the error
`cancelled`; the plugin then answers its own request with `cancelled`. The
user may take as long as they like: no time limit runs meanwhile. Do not write
the password to standard error or anywhere else.

**`form`** – shows a form, only during a command. See [`form`](#form).

**`ask`** – asks the user to choose, for example whether to trust a certificate. Only for
[file systems](#file-systems) and [commands](#commands).

| Parameter | Meaning |
|---|---|
| `key` | Required, 1 to 200 bytes: what the question is about, with everything the answer depends on (`certificate` and its fingerprint). |
| `title` | Required. One line. |
| `text` | Optional. Plain text of up to 2000 characters, in several lines if needed. |
| `choices` | Required, 1 to 5 tables: `id` (1 to 64 bytes), `label` (as `name`), and `remember` (`true`: lcmd gives this answer by itself when the same `key` comes again, and may keep it with the connection). |

```json ask
{"key":"certificate 3f:aa","title":"Unknown certificate","text":"mail.example.org\nFingerprint 3f:aa","choices":[{"id":"once","label":"Connect once"},{"id":"always","label":"Always trust","remember":true}]}
```

Result: `{"choice": "always"}`. When the user closes the dialog: the error `cancelled`. The dialog
says which plugin asks and shows its texts as they are, without any markup. Do not ask for
passwords this way.

**`read`** – reads a part of a file lcmd holds. Some methods name files by
a *source*, because the file may have no path (a member of an archive, a file on
a server):

| Member of a source | Meaning |
|---|---|
| `id` | The number to use in `read`; valid until the request it came with is answered. |
| `name` | The file name. |
| `size` | The size in bytes, when known. |
| `path` | The path, only when the file is a local one. Then it can be opened directly instead. |

| Parameter of `read` | Meaning |
|---|---|
| `source` | The `id` of the source. |
| `offset` | Where to start, in bytes. |
| `length` | How many bytes. |

The output is the bytes, fewer when the file ends before. The result is
`{"length": 65536}`, the number of bytes sent. An unknown source is the error
`not_found`.

## Forms

A form is a set of fields: texts, numbers, switches, lists to choose from, passwords. The plugin
only describes it. lcmd draws it, checks it and keeps the answers. The same description serves
three places:

| Form | Described in | Values |
|---|---|---|
| A connection of a [file system](#file-systems) | `fields` and `groups` of its table of `provides` | `connection.settings` |
| The settings page of the plugin | `[settings]` of the manifest | [`settings`](#settings) |
| A form before a [command](#commands) does its work | the method [`form`](#form) | its result |

Forms in this wider shape come with **lcmd 1.0.0-beta.3**: `[settings]`, the method `form`, the field
kind `choices`, groups and every key of a field beyond `key`, `type`, `label`, `labels`,
`required`, `default`, `min`, `max` and `choices`. [Versions](#versions) says what an older lcmd
does with them. lcmd says in the [handshake](#handshake) that it has them, with `"forms"` in
`features`; without it, do not use `form` or the parameters `field`, `setting` and `of` of
[`password`](#methods-of-lcmd).

### Fields

| Key of a field | Rule |
|---|---|
| `key` | Required. Characters as in `id`, at most 64. Each field of a form has another one. |
| `type` | Required: `text`, `number` (a whole number), `choice` (one of a list), `choices` (several of a list), `bool` or `secret` (a password). |
| `label`, `labels` | `label` is required: as `name`, in sentence case. `labels`: the label in other languages, as `names`. |
| `help`, `helps` | Optional: plain text shown below the field, at most 300 characters; `helps` in other languages, only with `help`. |
| `required` | `true`: must not be empty. Default `false`. |
| `default` | The value at first; not for `secret`. A list of values for `choices`. A `bool` without it is off. A `choice` without it shows its first entry. |
| `min`, `max` | Only for `number`. |
| `choices` | For `choice` and `choices`, required there: tables with `value`, `label` and optionally `labels`. Each has another `value`, a line of text that is not empty. |
| `browse` | Only for `text`: `"file"` or `"folder"`. A button opens the system's chooser. |
| `lines` | Only for `text`: 2 to 20. A box of that many lines; the value may hold line breaks (`\n`) and tabs. |
| `format` | Only for `text`: `"date"`. The value is `YYYY-MM-DD`, a day that exists, and there is a calendar to choose it. |
| `suggest` | Only for `text`: a list of values offered while typing. Other text is allowed. |
| `this_computer` | Not for `secret`: `true` when the value means something on this computer only, such as a path. Default `true` with `browse`, else `false`. |
| `show_if` | `{ field = "security", is = ["starttls"] }`: the field is shown only while this holds. |
| `default_when` | Not for `secret`: a list of `{ field, is, value }`. The first that holds gives the default, else `default` does. It changes what a field holds only while the user has not typed in it. |
| `group` | The `id` of a group of `groups`. |

A field has at most one of `browse`, `lines`, `format` and `suggest`. Unknown keys of a field
are ignored, and so is a value of `browse` or `format` that is not listed above: the field is then
a plain text field, as without the key. Later versions may add values; an lcmd that does not know
one shows a plain text field.

**Conditions.** `field` in `show_if` and `default_when` names a `choice` or `bool` field
**above** this one, so there are no loops. `is` lists values of that field: values of its
`choices`, or `true` and `false`; at least one. A condition holds while that field is shown and
has one of them.

**Groups** are tables with `id` (as the `id` of a plugin), `label`, optionally `labels`, and
`advanced` (`true`: folded at first). Fields without a group come as they are.

**What lcmd checks** before it takes values: `required` (a text that is not empty, at least one
of `choices`), a whole number from `min` to `max`, values that are in the list, a date that
exists, and the length: a value is one line of at most 4096 bytes without control characters,
with `lines` at most 16 KiB. A hidden field is not required and its value is not sent.
Everything else the plugin checks itself. There are no patterns.

A manifest that breaks a rule is refused as a whole.

### Settings

A top-level table `[settings]` of the manifest, with `fields` and optionally `groups`, is the
settings page of the plugin. lcmd shows it without starting the plugin and keeps the values,
also while the plugin is turned off.

```toml settings
[settings]

[[settings.fields]]
key = "max_open_mib"
type = "number"
label = "Largest message to open (MiB)"
labels = { pl = "Największa otwierana wiadomość (MiB)" }
help = "Larger messages can be copied but not opened."
default = 100
min = 1
max = 1024

[[settings.fields]]
key = "names"
type = "choice"
label = "Message names"
default = "full"
choices = [
  { value = "full", label = "Date, sender, subject" },
  { value = "subject", label = "Subject" },
]

[[settings.fields]]
key = "api_key"
type = "secret"
label = "Key of the translation service"
```

A plugin with such fields gets the values in the member `settings` of the parameters of
**every** request whose method has a dot (`filesystem.`, `archive.`, `command.` and so on). So
a change needs no message of its own, and a plugin that was stopped misses nothing:

```json settings-request
{"type":"request","method":"filesystem.list","params":{"scheme":"mail","connection":{"id":"5f0c","settings":{"server":"mail.example.org"}},"path":"/INBOX","settings":{"max_open_mib":100,"names":"full"}}}
```

Only declared fields are sent, with the defaults filled in, never a `secret`, and no hidden
field. A field without a value and without a default is missing, even a `required` one: lcmd
checks `required` on the settings page, but the user may never have opened it. A saved value
that no longer fits the field (another kind, out of range, a choice that is gone) is replaced by
the default. All values of one plugin are at most 64 KiB of JSON.

### `form`

A method of lcmd: shows a form and gives the answers. Only while the plugin works on
`command.run`; otherwise it is the error `unsupported`, as after the 20th form of one command.

| Parameter | Meaning |
|---|---|
| `key` | Required: names the form among those of the command, as the `id` of a plugin, at most 64 characters. lcmd keeps the last answers by it, but no passwords, and fills them in next time. |
| `text` | Optional: plain text above the fields, such as `3 pictures`. At most 2000 characters. |
| `ok` | Optional: the text of the button that accepts, at most 30 characters. |
| `fields` | Required: 1 to 32 [fields](#fields). |
| `groups` | Optional: their groups. |
| `values` | Optional: what fields hold at first, by `key`, instead of the last answers. A value that does not fit is left out. |
| `errors` | Optional: what is wrong with fields, by `key`; each at most 300 characters. |

The texts are those the user sees: write them in the `language` of the handshake. lcmd shows
them as plain text, without control characters and text direction marks. The heading of the
dialog is the title of the command, and lcmd writes below it which plugin asks.

```json form
{"type":"request","method":"form","for":7,"params":{"key":"resize","text":"3 pictures","ok":"Resize","fields":[{"key":"edge","type":"number","label":"Longest side (pixels)","default":1600,"min":16,"max":20000,"required":true},{"key":"format","type":"choice","label":"Format","default":"same","choices":[{"value":"same","label":"Same as before"},{"value":"jpeg","label":"JPEG"}]},{"key":"quality","type":"number","label":"Quality","default":85,"min":1,"max":100,"show_if":{"field":"format","is":["jpeg"]}},{"key":"target","type":"text","label":"Save in","default":"/home/ann/small","required":true,"browse":"folder"}]}}
```

```json form result
{"type":"result","result":{"values":{"edge":1600,"format":"jpeg","quality":85,"target":"/home/ann/small"}}}
```

`values` has the shown fields, by `key`: a text or a `secret` as a string, a `number` as a
number, a `choice` as its `value`, `choices` as a list of values, a `bool` as `true` or `false`.
A field left empty is missing; no default is put back. Secrets are never saved, and lcmd takes
them out of texts of the plugin it shows, like passwords.

When the user cancels, the answer is the error `cancelled`, and the plugin ends its command with
it:

```json form cancel
{"type":"error","code":"cancelled","message":"cancelled"}
```

The time limits of the command do not run while the form is open. The plugin checks what lcmd
cannot and shows the form again with `errors`, and with `values` so that the user finds it as
they left it:

```json form again
{"type":"request","method":"form","for":7,"params":{"key":"resize","ok":"Resize","fields":[{"key":"target","type":"text","label":"Save in","required":true,"browse":"folder"}],"values":{"target":"/root"},"errors":{"target":"This folder cannot be written to."}}}
```

Choices that depend on an answer need a second form after the first: lcmd does not ask the
plugin while a form is open. A request that breaks a rule is the error `invalid_params`.

### Passwords of forms

A connection form may have several `secret` fields, with one choice of keeping them for all.
The parameter `field` of [`password`](#methods-of-lcmd) says which one; without it, it is the
first:

```json password field
{"type":"request","method":"password","for":3,"params":{"field":"proxy_password"}}
```

A `secret` of the settings page is asked for with `setting`. lcmd answers from what is saved
and never opens a dialog; when nothing is saved, the error is `password_required`:

```json password setting
{"type":"request","method":"password","for":3,"params":{"setting":"api_key"}}
```

A command asks for the password of the folder it was started in, a place of this plugin, with
`of`:

```json password of
{"type":"request","method":"password","for":7,"params":{"of":"folder"}}
```

With `field` too, a command gets another password of that connection: the one of the `secret`
field of its form.

```json password of-field
{"type":"request","method":"password","for":7,"params":{"of":"folder","field":"proxy_password"}}
```

At most one of `key`, `field`, `setting` and `of` is given, except `of` with `field`. A `field`
or `setting` that the manifest does not declare as a `secret` is the error `invalid_params`, and
so is a `field` that the form of the folder's place does not have; `of` outside a command, or in
a folder that is no place of the plugin, is `unsupported`. A plugin never gets the password of
another plugin or of another place.

### A field at fault

When a server refuses something of a connection, the error of the request may name the field of
the form in the member `field`. lcmd marks it when the user edits the connection:

```json error field
{"type":"error","code":"unavailable","message":"No server with this name.","field":"host"}
```

A name that is no field of a connection form of the plugin is ignored.

## Archive types

A plugin with `kind = "archive"` makes files of a type open like folders: the
user browses them, views, copies out, unpacks, tests and searches what is inside
with the same commands as in a ZIP archive. With `can` the plugin also makes such
archives and changes them; without it they are read-only. A plugin may
have several such tables, one for each type.

```toml archive
[[provides]]
kind = "archive"
type = "mail"
label = "Mail message"
labels = { pl = "Wiadomość e-mail" }
suffixes = [".eml"]
mime_types = ["message/rfc822"]
signatures = [{ offset = 0, bytes = "52 65 63 65 69 76 65 64 3a" }]
check = true
local_path = false
ordered = false
can = ["create", "add", "delete", "rename", "links"]
encrypts = true
levels = [0, 9, 5]
```

| Key | Rule |
|---|---|
| `type` | Required. The name of the type, stable between versions: characters as in `id`, at most 32. Comes back in every request. Each type of a plugin has another one. |
| `label` | Required. What the user calls such a file, in sentence case. As `name`. |
| `labels` | Optional: the label in other languages, as `names`. |
| `suffixes` | Ends of file names, with the dot and in lower case: `.eml`, `.tar.lz`. At most 64 of 2 to 32 bytes, without `/`, `\` and control characters. |
| `mime_types` | MIME types as the system names them, in lower case. At most 64. |
| `signatures` | At most 64 tables: `bytes`, 2 to 64 bytes in hexadecimal digits (spaces allowed), are found at `offset`. An `offset` below 0 counts from the end of the file: `-22` is 22 bytes before it. The whole signature must lie in the first 2048 or the last 512 bytes. |
| `check` | `true`: lcmd asks with `archive.check` before it lists a file. Default `false`. |
| `local_path` | `true`: the plugin cannot work with [`read`](#methods-of-lcmd) and needs a file with a path. Default `false`. |
| `ordered` | `true`: members can only be read one after the other, from the first. Default `false`. |
| `can` | What [`archive.write`](#archivewrite) does: `create` a new archive (needs a suffix, the first one names it), and in an archive that exists `add` files and folders, `delete` them, `rename` them. `links`: symbolic links can be added; without it lcmd leaves them out and says so. At most 64 words; unknown ones are ignored. Default: none, the type is read-only. |
| `encrypts` | `true`: `archive.write` encrypts with a password. Default `false`: lcmd offers no password for new archives and adds no files to an archive that has encrypted ones. |
| `levels` | `[lowest, highest, default]`: the compression levels the user can choose for a new archive, numbers from 0 to 1000. |

At least one suffix, MIME type or signature is required.

### Which files a plugin gets

- **A plugin gets a file only when it is turned on and the file has one of its
  suffixes, MIME types or signatures.** One of them is enough. Those are looked at
  by lcmd; no plugin is started for that, however many such files a folder shows.
- **What lcmd recognises by its content itself, it opens itself.** A plugin for
  `.docx` does not get a file that is a ZIP archive. A plugin cannot ask to come
  first.
- Of several plugins the first by `id` gets the file, and of the types of one plugin
  the first in the manifest; when `archive.check` says no, the next one is asked.
- Files with a suffix of the plugin open like a folder with Enter. Those that only
  have a MIME type or a signature do with "Browse inside".
- Signatures counted from the end are not looked at in files that are themselves
  inside an archive.

### Requests about archives

Every request names the archive and says all the plugin needs to know: the
plugin may have been stopped since the last one. It may keep what it found out about
an archive, for example its list of members, as long as it can do without. lcmd
keeps the list itself, so a second look at a folder asks nothing.

| Parameter | Meaning |
|---|---|
| `type` | The type of the manifest. |
| `source` | The archive as a [source](#methods-of-lcmd), always with its `size`. |

With `local_path = true` the source always has a `path`: that of the file itself,
or of a private copy, when the archive is inside another one or on a server. The file
at `path` must not be changed. It must be closed when the request is answered,
because lcmd deletes the copy. Without `local_path` there is no `path` (except for
`archive.write`).

Texts of a plugin are checked like those of an archive. Names may hold anything:
lcmd shows names that would lead out of the archive, and names that occur twice,
changed, as it does for ZIP. Sizes are claims that lcmd checks against what arrives.

### `archive.check`

Only with `check = true`. Whether the file is one the plugin can list.

| Parameter | Meaning |
|---|---|
| `type`, `source` | As above. |
| `head` | The first bytes of the file in Base64, at most 2048. |
| `tail` | Its last bytes in Base64, at most 512. |

```json archive.check
{"type":"mail","source":{"id":1,"name":"invoice.eml","size":4711},"head":"UmVjZWl2ZWQ6","tail":"LS0NCg=="}
```

The result is `{"match": true}` or `{"match": false}`. A file that looks right but is
damaged is a match; `archive.list` then says what is wrong. The plugin may use `read`
when the bytes are not enough.

### `archive.list`

Lists the archive, or one folder of it.

| Parameter | Meaning |
|---|---|
| `type`, `source` | As above. |
| `folder` | The `id` of a `deferred` folder. Without it: the archive itself. |

```json archive.list
{"type":"mail","source":{"id":1,"name":"invoice.eml","size":4711}}
```

The members come in any number of `partial` messages, the result is `null`:

```json archive.list members
{"members":[
  {"name":"text","folder":true,"modified":1766570400},
  {"name":"text/message.txt","id":"1.1","size":120,"modified":1766570400.5},
  {"name":"invoice.pdf","id":"2","size":3000,"packed":4110,"method":"base64",
   "crc32":3735928559,"comment":"From the shop"},
  {"name_base64":"/3gudHh0","id":"3","size":10,"mode":420,"encrypted":true},
  {"name":"latest","link":"text/message.txt"},
  {"name":"attached","folder":true,"deferred":true,"id":"4"}
]}
```

| Member | Meaning |
|---|---|
| `name` | The path in the archive, with `/` between folders. Folders that are not listed themselves are added. |
| `name_base64` | Instead of `name`, when it is not UTF-8: its bytes in Base64. |
| `id` | Required for files and `deferred` folders: a text of 1 to 1024 bytes the plugin chooses. Requests name the member by it, so it says whatever the plugin needs to find the member again: a number, an offset, a path. Each member of the archive has another one, always the same while the archive does not change. |
| `folder` | `true` for a folder. |
| `deferred` | `true` for a folder that is listed by a request of its own when the user opens it, for contents that take long to list. Not in an `ordered` type. |
| `size` | Required for files: the exact number of bytes `archive.read` will send. |
| `packed` | The bytes it takes in the archive. |
| `modified`, `created`, `accessed` | Seconds since 1970-01-01 UTC, also with a fraction or negative. |
| `mode` | Unix permission bits as a number: 420 is `0o644`. |
| `attributes` | Attributes of DOS and Windows as a number: 1 read-only, 2 hidden, 4 system, 32 archive. |
| `crc32` | The CRC-32 of the contents. lcmd checks it. |
| `encrypted` | `true` when a password is needed to read it. |
| `link` | A symbolic link to this target; not a file or folder then. lcmd follows it only inside the archive. |
| `method`, `comment` | Texts for the user, at most 100 and 32,768 bytes. |

Everything but the name is optional where nothing else is said. In a `deferred`
folder the names are relative to that folder.

A plugin that must read a file to the end to know its `size` has to do that here.

### `archive.read`

Not for `ordered` types. Sends one file.

| Parameter | Meaning |
|---|---|
| `type`, `source` | As above. |
| `member` | The `id` of the file. |

```json archive.read
{"type":"mail","source":{"id":1,"name":"invoice.eml","size":4711},"member":"2"}
```

The output is the contents from the first byte to the last, the result `null`. Several
requests may run at once. lcmd cancels a request when it has seen enough. Fewer or more
bytes than the `size` listed, an error, or the end of the plugin make the read fail:
lcmd never takes a part for the whole.

### `archive.extract`

Only for `ordered` types, instead of `archive.read`. Sends files in one pass over the
archive: one file when the user looks at it, many when they unpack, test or copy a
folder. That way an archive that is compressed as a whole is not read again for each file.

| Parameter | Meaning |
|---|---|
| `type`, `source` | As above. |
| `members` | The `id`s of the files wanted, in the order they were listed. Without it: all files. |

```json archive.extract
{"type":"cabinet","source":{"id":1,"name":"a.cab","size":9000,"path":"/home/me/a.cab"},"members":["0","2","7"]}
```

The plugin goes through the files in the order they were listed and sends for each one
that is wanted

1. a `partial` message that says it begins,
2. its contents as data of the output,
3. a `partial` message that says it is complete, or that it failed.

```json archive.extract parts
[{"begin":"0"},{"done":"0"},{"begin":"2"},{"failed":"2","code":"invalid_data","message":"The checksum is wrong."}]
```

A file can fail without `begin`, and before all of its data was sent. After `failed`
the plugin goes on with the next file. An error of the whole request ends the pass, and
lcmd may ask again for the files after that one. The output is one stream for all files: its end
is sent once, before the result `null`.

lcmd stops a pass by `cancel` as soon as it has what it needs.

### `archive.write`

Only for types with `can`. Writes a whole archive into a new file: an empty one or the
archive at `source`, with the changes. **The archive itself is never changed**: lcmd
looks at the new file and puts it in the place of the old one. A plugin whose library can only
change an archive in place copies it to `output` first and changes the copy.

| Parameter | Meaning |
|---|---|
| `type` | The type of the manifest. |
| `source` | The archive to change, always with a `path`. Missing for a new archive. |
| `output` | The path of the file to write. It does not exist yet; its folder is a private one and may be used for other temporary files. |
| `changes` | How many changes the input has. |
| `size` | The bytes of all files to add, for the progress. |
| `level` | The compression level the user chose, one of `levels`. Only for a new archive. |
| `encrypt` | `true`: encrypt the files that are added. Default `false`. |

```json archive.write
{"type":"mail","source":{"id":1,"name":"invoice.eml","size":4711,"path":"/home/me/invoice.eml"},"output":"/home/me/.lcmd-part-4711-x1/invoice.eml","changes":6,"size":12,"encrypt":true}
```

The input are the changes, one JSON object in each line (UTF-8, `\n` at the end of
every line), so that there can be more of them than fit into a message:

```json archive.write changes
[{"change":"delete","name":"text/old.txt","id":"1.2"},
 {"change":"delete","name":"text","folder":true},
 {"change":"rename","name":"invoice.pdf","id":"2","to":"bills/may.pdf"},
 {"change":"add","name":"notes","folder":true,"modified":1766570400,"mode":493},
 {"change":"add","name":"notes/a.txt","path":"/home/me/a.txt","size":12,"modified":1766570400.5,"mode":420,"replace":true,"id":"3"},
 {"change":"add","name":"latest","link":"notes/a.txt"}]
```

(The example is a list to be readable; the input has no brackets and no commas between
the lines.)

| `change` | What to do |
|---|---|
| `delete` | Leave out the member `name`. |
| `rename` | Store the member `name` as `to`, the whole new path. |
| `add` | Store a new member `name`: a folder with `folder`, a link to the target `link`, otherwise the file at `path` with `size` bytes. `modified` and `mode` are those of the original, for types that keep them. With `replace` a member of this name is in the archive and goes. |

`name` and `to` have `/` between folders and never a `\`: lcmd does not pack files with one in
their name into the archives of plugins, and says so. A member that is in the archive also comes with the
`id` it was listed with, if it has one, and `folder`. **Go by the `id`**: names can occur twice, and lcmd
shows some in another way. Folders are not
meant with their contents: lcmd sends a change for each member that is listed, first the
deletions (what is in a folder before the folder), then the renames, then the additions (a
folder before what is in it). Only what is in `can` is asked for. A folder that is only a
part of names is not mentioned, except as one to add.

Read the files at `path` only; they belong to the user. The result is `null`. Before it

- the file at `output` must be complete, and
- the plugin must have closed it, the archive and the files it added: on
  Windows lcmd can otherwise not put the new archive in its place.

Send `progress` with the bytes of `size` that are done; also without added files at
least every few seconds. An archive without members is one, too, when the user
deletes everything. When the format cannot store something (a name, an empty folder),
answer with `unsupported` and a sentence that says what: lcmd shows it.

lcmd lists the new file with `archive.check` and `archive.list` and compares: what was added or renamed must be
there with its size, encrypted if it had to be; what was deleted must be gone; everything else
must be as before, with the same sizes and `crc32`. If not, or after an
error, a crash or `cancel`, lcmd deletes the new file and the archive stays as it was.
The same when another program changed the archive in the meantime.

An archive that lists a `deferred` folder cannot be changed, because lcmd does not know
all of it. The same holds for archives inside other archives and on servers.

### Passwords of archives

Use the method [`password`](#methods-of-lcmd). For the methods of archives lcmd answers it at
once, and never by asking the user while the plugin waits:

- with the password lcmd knows for this archive, or
- with the error `password_required` when it knows none, or
- with the error `wrong_password` when the parameter `wrong` is `true`.

In the last two cases answer the request with the same error. lcmd then asks the user and
sends the whole request again. So the plugin needs one attempt, not a loop: ask for the
password, try it, and when it does not fit, ask again with `wrong` and pass the error on, or
answer with the error `wrong_password` right away.

`archive.list` asks for it only when even the names are encrypted. Reading may ask only
for members listed with `encrypted`. One password counts for the whole archive.

`archive.write` asks when `encrypt` is `true` (lcmd takes it as an error if it does not), and
when it needs the password to change the archive. For a new archive the user typed it before; for
one with encrypted members it is that of the archive: check that it fits, so that no
archive gets two passwords.

## File systems

A plugin with `kind = "filesystem"` adds places that open in a panel like folders on a
server: a protocol lcmd does not know, or anything else that looks like folders and files.
The user copies, views, searches and, where the plugin can, changes them with the same
commands as everywhere. A plugin may have several such tables.

```toml filesystem
[[provides]]
kind = "filesystem"
scheme = "mail"
label = "Mail server"
labels = { pl = "Serwer poczty" }
can = ["ranges", "remove"]
requests = "one_per_connection"
ignores_case = false
local_path = false

[[provides.fields]]
key = "server"
type = "text"
label = "Server"
labels = { pl = "Serwer" }
required = true

[[provides.fields]]
key = "port"
type = "number"
label = "Port"
default = 993
min = 1
max = 65535

[[provides.fields]]
key = "security"
type = "choice"
label = "Security"
default = "tls"
choices = [
  { value = "tls", label = "TLS" },
  { value = "starttls", label = "STARTTLS" },
]

[[provides.fields]]
key = "all"
type = "bool"
label = "Also folders not subscribed to"

[[provides.fields]]
key = "password"
type = "secret"
label = "Password"
```

| Key | Rule |
|---|---|
| `scheme` | Required. The name of the file system, stable between versions: 1 to 32 characters of `a-z`, `0-9` and `-`, starting with a letter. Comes back in every request. Each file system of a plugin has another one. |
| `label` | Required. What the user calls such a place, in sentence case. As `name`. |
| `labels` | Optional: the label in other languages, as `names`. |
| `can` | What the plugin can do besides listing and reading, see below. Default: nothing, so places are read only. |
| `requests` | How many requests lcmd sends at a time: `"one"` (the default) for the whole file system, `"one_per_connection"`, or `"many"`. |
| `ignores_case` | `true`: `A` and `a` are the same name. Default `false`. |
| `local_path` | `true`: contents go through files with a path instead of data streams, see [`filesystem.read`](#filesystemread) and [`filesystem.write`](#filesystemwrite). Default `false`. |
| `remove_note` | What deleting means in these places, when the file is not gone for good: one or two sentences of plain text, at most 300 characters, without control characters. The question before deleting shows it instead of saying that the files are deleted permanently. Only with `remove`. |
| `remove_notes` | Optional: that text in other languages, as `names`. Only with `remove_note`. |
| `fields` | The [form](#forms) for a connection, at most 32 fields. Without fields there is one place, and the plugin lists its connections itself, as folders at the root. |
| `groups` | The groups of that form. |

| In `can` | Meaning |
|---|---|
| `write` | Create and replace files. Needs `rename` or `atomic_write`. |
| `atomic_write` | A file that is replaced keeps its old contents until the new ones are complete. Otherwise lcmd writes under a temporary name and renames. |
| `append` | Go on writing at the end of a file (to resume a copy). |
| `ranges` | Read a part of a file. |
| `create_folder` | Create folders. |
| `remove` | Delete files and links. |
| `remove_folder` | Delete empty folders. Needs `remove`. Without it lcmd refuses to delete a folder, or to move one out, before anything is touched; copying folders out stays possible. |
| `rename` | Rename within a folder. |
| `move` | Rename into another folder of the same place. |
| `copy` | Copy files within a place without sending them through lcmd. |
| `set_modified` | Set the modification time. |
| `set_mode` | Set the Unix permission bits. |
| `space` | Say how much room is left. |

Unknown words in `can` are ignored. lcmd offers only what is listed, and refuses the rest
before an operation starts.

The keys of a field and what lcmd checks are those of every form: [Fields](#fields). A connection
form may also have `groups`, and several `secret` fields.

### Places

lcmd names a place by the URI

```text
lcmd-plugin://<connection>@<scheme>.<plugin id>/<path>
```

and without `<connection>@` when the file system has no fields. The user sees it in the
path bar, the session and bookmarks keep it. The plugin's id is part of it, so `scheme` never
takes anything away from lcmd, the system or another plugin: two plugins with the scheme
`mail` have different places. When the plugin is turned off or missing, its places stay where
they are and say so when they are opened; that starts nothing.

Every request says all the plugin needs to know, as it may have been stopped since the last
one:

| Parameter | Meaning |
|---|---|
| `scheme` | The one of the manifest. |
| `connection` | Only with fields: the `id` of the connection, which stays the same while the user keeps it, and its `settings`, by the `key` of the fields. Fields left empty or hidden are missing, a `secret` always is. |
| `path` | The file or folder: `/` for the root, otherwise `/` before each name. Not in `filesystem.connect`. |

A plugin may keep a connection to a server open between requests and find it again by the
`id`. It must look whether the `settings` are still the same, and connect again when the
connection was lost.

### `filesystem.connect`

lcmd sends it when the user opens a place that needs an answer from them, and when they
choose to try again after an error. The plugin connects and logs in.

```json filesystem.connect
{"scheme":"mail","connection":{"id":"5f0c","settings":{"server":"mail.example.org","port":993,"security":"tls"}}}
```

The result is `null`. A plugin that has nothing to connect to answers at once.

**Questions to the user.** Only while the plugin works on this request, the methods
[`password`](#methods-of-lcmd) and [`ask`](#methods-of-lcmd) open a dialog. During every other
request of this kind lcmd answers them at once: with what it knows, or with one of the errors
`password_required`, `wrong_password` and `question_required`. Answer the request with the same
error. lcmd then offers the user to connect, and sends `filesystem.connect`.

- lcmd remembers a password until it ends. For a place saved in the network locations the user
  can choose to keep it for good, in the keyring or encrypted in the settings: each `key` on
  its own, at most 64 of them for one place. Ask for it each time you log in, do not keep it
  anywhere else, and do not write it to standard error or into an error message.
- Use the same `key` for the same password every time. Only your plugin gets it back, for the
  same file system and connection.
- What the user wants kept is saved once `filesystem.connect` succeeds.
- Ask again with `wrong` when a password was refused. lcmd then asks the user, also when it is
  a saved one, and does not send it again.

### `filesystem.list`

Lists the folder `path`.

```json filesystem.list
{"scheme":"mail","connection":{"id":"5f0c","settings":{"server":"mail.example.org"}},"path":"/INBOX"}
```

The entries come in any number of `partial` messages, and the panel shows them as they come:
send the first ones soon, then a few hundred at a time.

```json filesystem.list entries
{"entries":[
  {"name":"Archive","folder":true},
  {"name":"1 Invoice.eml","size":4711,"modified":1766570400.5,"created":1766570400},
  {"name":"2 Photos.eml","size":3000000,"estimated":true,"mode":420,"attributes":1},
  {"name":"latest","link":"1 Invoice.eml","size":4711},
  {"name":"old","link":"/Gone","folder":true,"broken":true}
]}
```

| Member | Meaning |
|---|---|
| `name` | Required. The name, not a path: 1 to 1024 bytes without `/` and the null character, not `.` or `..`. |
| `folder` | `true` for a folder, and for a link to one. |
| `size` | The size of a file: exactly the number of bytes `filesystem.read` sends. |
| `estimated` | `true`: `size` is only about right. |
| `modified`, `created` | Seconds since 1970-01-01 UTC, also with a fraction or negative. |
| `mode` | Unix permission bits as a number: 420 is `0o644`. |
| `attributes` | Attributes of DOS and Windows as a number: 1 read-only, 2 hidden, 4 system, 32 archive. |
| `link` | A symbolic link to this target, a text to show. Requests with the path of the link read what it leads to, but remove, rename and change the link itself. |
| `broken` | `true`: the link leads nowhere. |

Each name once: lcmd leaves out a name it has seen before. A name that breaks the rule makes
the whole listing fail, because a file the user cannot see would be lost when they move the
folder: replace such characters yourself, always in the same way (the helpers have
`safe_name`).

The result is `null`, or says that less is possible in this folder and those inside it than
`can` in the manifest says:

```json filesystem.list result
{"can":["remove"]}
```

Here files can be deleted and folders cannot, also where the manifest lists `remove_folder`.

### `filesystem.stat`

What `filesystem.list` says about one entry; parameters as there. The result is the entry, and
its `name` may be missing. `not_found` when it does not exist. lcmd does not ask about the root.

```json filesystem.stat result
{"name":"1 Invoice.eml","size":4711,"modified":1766570400.5}
```

### `filesystem.read`

Sends a file, or a part of it.

| Parameter | Meaning |
|---|---|
| `offset` | Where to start, in bytes. Default 0. Only with `ranges`. |
| `length` | How many bytes; fewer only when the file ends before. Without it: to the end. Only with `ranges`. |
| `local_path` | Only with `local_path = true` in the manifest: write the file to this path, which does not exist yet, instead of sending it. |

```json filesystem.read
{"scheme":"mail","connection":{"id":"5f0c","settings":{"server":"mail.example.org"}},"path":"/INBOX/1 Invoice.eml","offset":4096,"length":262144}
```

The output is the bytes. The result is their number:

```json filesystem.read result
{"length":615}
```

lcmd compares the number with what arrived, and both with the `size` from `filesystem.stat`
unless that is `estimated`. If anything differs, reading fails: lcmd never takes a part for the
whole. When the connection breaks in the middle, answer with an error, not with a shorter file.

With `ranges` lcmd reads parts of up to 4 MiB. Without it, a file is read from the
beginning; for a viewer or an archive that has to jump around, lcmd makes a private temporary copy of
the whole file first.

### `filesystem.write`

Only with `write`. Creates or replaces a file. The input is the contents.

| Parameter | Meaning |
|---|---|
| `offset` | Only with `append`: keep this many bytes of the file, cut off the rest, and write after them. |
| `new` | `true`: fail with `already_exists` when the name is taken. |
| `size` | How many bytes will come, when lcmd knows it. |
| `local_path` | Only with `local_path = true` in the manifest: take the contents from this file; there is no input then. It is deleted after the answer. |

```json filesystem.write
{"scheme":"files","path":"/new.txt","size":12}
```

The result is the number of bytes written, as for `filesystem.read`; lcmd compares it with what
it sent. Answer only when the file is stored. When the request is cancelled or the input stays
incomplete, a plugin with `atomic_write` leaves the old file as it was.

lcmd sends `cancel` as soon as the user cancels the job, also after the last byte, while the
plugin is still storing the file. Stop then if you can and answer at once; a plugin without
`atomic_write` may leave a part, which lcmd removes with `filesystem.remove` when it wrote under
a temporary name. lcmd counts a cancelled file as not written, whatever the answer says: a move
keeps its source. A plugin that cannot tell whether a server stored the file looks that up when
it is next asked about the name, so that trying again does not store it twice.

### Changes

Each only when it is in `can`. The result is `null`.

`filesystem.create_folder` creates the folder `path`; `already_exists` when the name is taken.

```json filesystem.create_folder
{"scheme":"files","path":"/new"}
```

`filesystem.remove` deletes the file or the link `path` or, with `folder` (only with
`remove_folder`), the empty folder. lcmd empties a folder itself first.

```json filesystem.remove
{"scheme":"files","path":"/new","folder":true}
```

`filesystem.rename` renames or moves `path` to `to`, a path in the same place. lcmd looks first
whether `to` is free; if something is there all the same, answer `already_exists` rather than
replace it.
`filesystem.copy` copies a file there and replaces one that exists; a plugin that cannot copy
these two answers `unsupported`, and lcmd copies the data itself.

```json filesystem.rename
{"scheme":"files","path":"/a.txt","to":"/b.txt"}
```

`filesystem.set` sets `modified` (seconds since 1970) or `mode`, or both.

```json filesystem.set
{"scheme":"files","path":"/a.txt","modified":1766570400.5,"mode":420}
```

`filesystem.space` says how much room there is for the folder `path`, in bytes; `total` is
optional. Its result:

```json filesystem.space result
{"available":1000000,"total":5000000}
```

### One request at a time

With `requests = "one"` or `"one_per_connection"` the plugin never has two requests about files at
once. lcmd waits with the next one, also when two panels show the same place. It then reads a whole file,
or a part with `ranges`, before it hands out the first byte, and collects a file to be written before it sends
it: a copy within a place would otherwise need two requests at the same time.

## Metadata

A plugin with `kind = "metadata"` gives files properties: fields that the user
can show in custom columns, sort by, use in scripts and in multi-rename, and see
in the Properties dialog. The fields are in the manifest, so lcmd knows them
without starting the plugin. A plugin may have several such tables, each with its
own files and fields.

```toml metadata
[[provides]]
kind = "metadata"
id = "book"
name = "E-book"
names = { pl = "E-book" }
suffixes = [".epub"]
mime_types = ["application/epub+zip"]

[[provides.fields]]
id = "title"
label = "Title"
labels = { pl = "Tytuł" }
type = "text"

[[provides.fields]]
id = "pages"
label = "Pages"
type = "number"
unit = "pages"
```

| Key | Rule |
|---|---|
| `id` | Required. The stable name of the table: 1 to 32 characters of `a-z`, `0-9`, `-` and `_`. Each table of a plugin has another one. |
| `name` | Required. What the user calls these fields. As the `name` of the manifest. |
| `names` | Optional: the name in other languages. |
| `suffixes` | Ends of file names, with the dot and in lower case, as for [archive types](#archive-types). At most 64. |
| `mime_types` | MIME types in lower case. At most 64. |
| `all` | `true`: every file. One of `suffixes`, `mime_types` and `all` is required. |
| `folders` | `true`: folders are asked about too. Default `false`. |
| `requests` | `one`: the plugin takes one `metadata.read` of this table at a time. Default `many`: a few at once. |
| `fields` | 1 to 200 tables. |

| Key of a field | Rule |
|---|---|
| `id` | Required. 1 to 64 characters of `a-z`, `0-9`, `-` and `_`, once in the table. |
| `label` | Required. As `name`. |
| `labels` | Optional: the label in other languages. |
| `type` | Required: `text`, `number`, `size` (bytes), `date`, `duration` (seconds) or `bool`. |
| `unit` | Optional, at most 20 characters: written after the value of a number. |

The key of a field in lcmd is `plugin.<plugin id>.<id of the table>.<id of the
field>`; it is stored in the columns of the user, so do not rename an id.

lcmd asks only about local files (not about members of archives, files on
servers, or files that would have to be downloaded first).

### `metadata.read`

The values of some fields of one file.

| Parameter | Meaning |
|---|---|
| `id` | The id of the table. |
| `source` | The file as a [source](#methods-of-lcmd), with its `path` (left out when it is not valid Unicode: then use `read`) and, when known, its `size`. A folder has a source too, without `size`; it cannot be read with `read`. |
| `modified` | Optional: seconds since 1970 when the file was last changed. |
| `folder` | `true` when it is a folder. Left out otherwise. |
| `fields` | The ids of the wanted fields. |

```json metadata.read
{"id":"book","source":{"id":1,"name":"emma.epub","size":48213,"path":"/home/anna/emma.epub"},"modified":1766570400.5,"fields":["title","pages"]}
```

The result has the values by field id. A field the file does not have is left out
(or is `null`).

```json metadata.read result
{"values":{"title":"Emma","pages":412}}
```

| Type | Value |
|---|---|
| `text` | A string. Control characters become spaces; more than 1024 characters are cut. |
| `number` | A finite number. |
| `size` | A whole number of bytes, not negative. |
| `date` | Seconds since 1970-01-01 UTC, may have a fraction; years 1 to 9999 (at most 253402300799 either way). |
| `duration` | Seconds, from 0 to 1,000,000,000,000. |
| `bool` | `true` or `false`. |

A value of another type, or out of range, is treated as missing; fields that were
not asked for are ignored.

lcmd asks in the background when a value is shown or needed, and keeps what it
got until the file's size or time changes, also when the answer is an error. It
gives a request up (with `cancel`) when nothing waits for it any more, for
example when the folder was left. The general [time
limits](#time-limits-cancelling-and-restarts) apply, so a slow field needs
`progress`.

## Commands

A plugin can add commands to lcmd. They are listed in the command palette, in the
"Plugins" submenu of the panel's context menu and of the main menu, and can be given shortcuts
and toolbar buttons like lcmd's own. One table of `provides` is one command:

```toml command
[[provides]]
kind = "command"
id = "count-lines"
title = "Count lines"
titles = { pl = "Policz wiersze" }
description = "Counts the lines of the marked text files."
for = "files"
suffixes = [".txt", ".md"]
mime_types = ["text/plain"]
local = false
icon = "accessories-text-editor-symbolic"
shortcut = "<Control><Alt>l"
```

| Key | Rule |
|---|---|
| `id` | As the plugin's `id`, but at most 32 characters and without dots. Different for each command of the plugin. It must stay the same between versions, as the user's shortcuts name it. |
| `title` | 1 to 100 characters, no control characters. |
| `titles` | Optional: the title in other languages, as `names`. |
| `description`, `descriptions` | Optional: what it does, as those of the plugin. |
| `for` | What must be marked, or focused when nothing is marked: `files`, `folders` (only those), `any` (the default: files and folders) or `none` (nothing; the command is offered for the folder itself). |
| `suffixes` | Optional, only with `for = "files"`: every file must have one of these endings (a dot and lower case characters; the case of the file name does not count). At most 64. |
| `mime_types` | Optional, only with `for = "files"`: or one of these MIME types, in lower case. At most 64. |
| `local` | `true` when the command needs every item (with `for = "none"`: the folder) to have a `path`. |
| `icon` | Optional: the name of a symbolic icon of the theme, ending in `-symbolic`, at most 100 characters. |
| `shortcut` | Optional: a shortcut the plugin proposes, in GTK syntax, at most 64 characters. lcmd shows it in the keyboard editor and never takes it by itself. |

A command that cannot run on what is marked or focused is greyed out with the reason, or left
out of the context menu. Registering commands does not start the plugin.

### `command.run`

lcmd sends it when the user runs a command. It runs as a job: several at once are possible, the
user can cancel it (`cancel`), and `progress` shows in the job list, with its `message`, and `done`
of `total` as a fraction. lcmd reserves no files for it, so it does not wait for other jobs.
The [time limits](#time-limits-cancelling-and-restarts) apply: send `progress` when the work
takes long.

```json command.run
{"command":"count-lines","folder":{"name":"notes","path":"/home/ann/notes"},"items":[{"name":"todo.txt","folder":false,"size":120,"modified":1767225600.5,"path":"/home/ann/notes/todo.txt"},{"name":"old.txt","folder":false,"source":1}],"other_folder":{"name":"mail","place":{"scheme":"mail","connection":"5f0c","path":"/inbox"}},"language":"en"}
```

| Parameter | Meaning |
|---|---|
| `command` | The `id` of the command. |
| `folder` | The folder of the active panel. |
| `items` | What is marked there, or the focused item; at most 10,000, and none with `for = "none"`. |
| `other_folder` | The folder of the other panel. |
| `language` | The language of lcmd, as in the handshake. |

A folder has its `name` (for texts; it may be empty), `path` when it is a local folder whose path
is Unicode, and `place` (`scheme`, `connection` when the file system has a form, `path`) when it is
a place of this plugin. With the feature `forms`, `folder.place` of a file system with a form also
has the `settings` of the connection, as in `connection` of the [requests about places](#places),
since the plugin may have been stopped meanwhile. Other places are not named. In a list of search results or a branch view
the items are not all in `folder`; use their `path`.

An item has `name`, `folder` (whether it is one), `size` (files only, when known), `modified`
(seconds since 1970, when known) and either `path`, as above, or for a file `source`: the id to
use with [`read`](#methods-of-lcmd) while this request lasts. A folder without a path has neither.
Names that are not Unicode are changed in `name`.

While the request lasts the plugin may use [`password`](#methods-of-lcmd),
[`ask`](#methods-of-lcmd), [`form`](#form) and `read`. A password is asked for each time (`key` has
no effect; [`of`](#passwords-of-forms) gives that of the folder);
an answer to `ask` with `remember` is kept until lcmd exits.

The result is `null`, or an object in which every member is optional:

```json command.run-result
{"message":"2 files, 14 lines","text":"todo.txt 12\nold.txt 2","refresh":[{"path":"/home/ann/notes"}],"open":{"place":{"scheme":"mail","connection":"5f0c","path":"/sent"}},"select":["report.txt"]}
```

| Member | Meaning |
|---|---|
| `message` | A short notification: plain text, at most 500 characters; shown in one line. |
| `text` | A longer result, shown in a dialog from which it can be copied: plain text of at most 256 KiB. |
| `refresh` | At most 16 folders whose panels read them again. |
| `open` | A folder to open in the panel the command ran in. When the user has gone elsewhere meanwhile, lcmd offers it instead. |
| `select` | At most 1000 names in `open`, or in the folder the command ran in; lcmd puts the cursor on the first. |

A folder in the result has exactly one of `path` (absolute and local, at most 32 KiB) and `place`
(of a file system of this plugin; `path` is `/`, or `/` before each name). A name in `select` is
one file name. A result that breaks a rule is a breach of the protocol, and nothing of it is done.

An error is shown with the command's title and the plugin's name. When the user turns the plugin
off, its commands are cancelled and removed; shortcuts assigned to them are kept.

## Viewers

A plugin with `kind = "viewer"` shows files in the viewer (F3) and Quick View:
pictures of formats lcmd does not read, or other contents as text, Markdown or a
table. lcmd draws all of it; a plugin sends no widgets and no web content. A
plugin may have several such tables.

```toml viewer
[[provides]]
kind = "viewer"
id = "qoi"
name = "QOI picture"
names = { pl = "Obraz QOI" }
suffixes = [".qoi"]
mime_types = ["image/qoi"]
signatures = [{ bytes = "71 6f 69 66" }]
gives = ["picture"]
thumbnails = true
```

| Key | Rule |
|---|---|
| `id` | Required. 1 to 32 characters of `a-z`, `0-9`, `-` and `_`. Each table of a plugin has another one. |
| `name` | Required. What the user calls this view. As the `name` of the manifest. |
| `names` | Optional: the name in other languages. |
| `suffixes`, `mime_types`, `signatures` | Which files, as for [archive types](#which-files-a-plugin-gets). One of them is required. |
| `gives` | Required, a list: `"picture"` alone, or one or more of `"text"`, `"markdown"`, `"rows"` and `"table"`: what `viewer.show` may answer. Unknown words are ignored. |
| `thumbnails` | Only with `picture`. `true`: lcmd asks for thumbnails too. They are chosen by name and MIME type, not by signatures. |

In the viewer the view is one more mode next to the built-in ones, named by the
plugin (keys 5 to 7; at most 3 for one file). It is the mode a file opens in,
except for pictures lcmd reads itself; the user's choice is remembered for each
file name extension. When the plugin is turned off or fails, lcmd shows the file
as it would without it, with the reason in the status line.

A file may be a member of an archive or a copy of a file on a server, so a
`path` is not promised: the plugin reads with `read`, in any order and in ranges
of any size. The `size` always comes with a source of these methods. lcmd
cancels a request whose file is no longer looked at. Several requests may run at
once. The general [time limits](#time-limits-cancelling-and-restarts) apply;
lcmd gives a thumbnail up after 60 seconds in all.

### `viewer.picture`

The picture of a file, for a table that gives pictures.

| Parameter | Meaning |
|---|---|
| `id` | The id of the table. |
| `source` | The file as a [source](#methods-of-lcmd). |
| `max_edge` | Optional: the longest edge in pixels that is needed (thumbnails). The plugin may decode a smaller picture and never needs to enlarge one. |

```json viewer.picture
{"id":"qoi","source":{"id":1,"name":"cat.qoi","size":48213,"path":"/home/anna/cat.qoi"},"max_edge":256}
```

The plugin sends one `partial` result that describes the data, then the data as
the output stream, then the result (any value; it is ignored).

```json viewer.picture partial
{"width":640,"height":480,"oriented":false,"orientation":6,"alpha":true,"format":"rgba","stride":2560}
```

| Member | Meaning |
|---|---|
| `width`, `height` | The size of the pixels that follow. |
| `format` | `png`: the data is a PNG file of that size. `rgba`: rows of pixels, 8 bits for red, green, blue and alpha, the alpha not multiplied into the colours. |
| `stride` | For `rgba`: bytes from one row to the next, at least 4 × `width` (the default). The data is exactly `stride` × `height` bytes. |
| `alpha` | `false` (the default): lcmd takes every pixel of `rgba` as opaque. |
| `oriented` | `true` (the default): the orientation stored in the file is applied to the pixels. |
| `orientation` | With `oriented = false`: the Exif orientation lcmd still applies, 1 to 8. Without it lcmd reads the one of the file. |

lcmd checks the numbers against the [limits](#limits), without overflow, before
it allocates memory, and refuses a picture whose data is shorter or longer than
stated.

### `viewer.show`

Any other content, for a table that does not give pictures.

| Parameter | Meaning |
|---|---|
| `id` | The id of the table. |
| `source` | The file as a [source](#methods-of-lcmd). |

```json viewer.show
{"id":"tables","source":{"id":1,"name":"library.sqlite","size":81920}}
```

The first `partial` result says what follows in `as`, one of the words of
`gives`; a table also has the names of its `columns` (1 to 64):

```json viewer.show partial
{"as":"table","columns":["Table","Rows"]}
```

| `as` | What follows |
|---|---|
| `text` | Plain text in UTF-8 as the output stream. Parts may be coloured with `spans` in `partial` results. |
| `markdown` | Markdown in UTF-8 as the output stream, shown as lcmd previews Markdown. Pictures it names are not loaded. |
| `rows` | `rows` in `partial` results, each a key and a value. |
| `table` | `rows` in `partial` results, each with a cell for each column. |

Later `partial` results (the first may have these too) add `rows`, an array of
arrays of strings, or `spans`:

```json viewer.show rows
{"rows":[["books","412"],["authors","87"]]}
```

```json viewer.show spans
{"spans":[[0,0,6,"keyword"],[0,7,12,"string"]]}
```

A span is the line (from 0), the first byte and the byte after the last one in
that line's UTF-8 text, and a kind: `keyword`, `string`, `number`, `comment`,
`key`, `tag`, `punctuation`, `added`, `removed` or `changed`. Spans of other kinds, overlapping ones and those that do
not fit the line are left out. Cells have no control characters and are cut
after 1024 characters; missing cells of a row are empty, further ones are left
out.

The result may say that the plugin left something out:

```json viewer.show result
{"more":true}
```

lcmd shows then, as when it cuts at a limit itself, that the view is not
complete. It cancels the request when it has all it takes.

## Errors

| `code` | Meaning |
|---|---|
| `unknown_method` | The method does not exist. |
| `invalid_params` | The parameters are wrong. |
| `unsupported` | The method exists but cannot do this. |
| `unsupported_version` | None of the offered protocol versions is spoken. |
| `cancelled` | Stopped because of `cancel`, or by the user. |
| `not_found` | The file, folder or member does not exist. |
| `already_exists` | The name is taken. |
| `permission_denied` | Access was refused. |
| `password_required` | A password is needed and none could be had. |
| `wrong_password` | The password was refused. |
| `question_required` | The user has to be asked, which is not possible during this request. |
| `invalid_data` | The file is damaged or not of the expected format. |
| `no_space` | No room left at the target. |
| `unavailable` | A server or device cannot be reached. |
| `busy` | Too many requests at once. |
| `io` | Reading or writing failed in another way. |
| `internal` | Anything else, such as a bug in the plugin. |

A code not in the table counts as `internal`. `message` is one short sentence
for the user, in the language of the handshake; lcmd adds the name of the
plugin, removes control characters and passwords it gave the plugin, and cuts it after 500
characters. Use the code that says what happened, as lcmd acts on it: it shows the sentence
also for `not_found`, `already_exists`, `permission_denied` and `unsupported`. (A sentence
with `unsupported` for `filesystem.rename`, `filesystem.copy` or `filesystem.set` is not shown:
lcmd then does the work another way.)

## Time limits, cancelling and restarts

The times are lcmd's defaults, not part of the protocol.

- The handshake must be answered within 10 seconds.
- A request has no total time limit, but lcmd gives up when it has heard
  nothing about it for 30 seconds while it was waiting for the plugin. Any
  frame of that request counts. A plugin that works for long without a result
  sends `progress`, every few seconds.
- After `cancel` (also sent when lcmd gives up) the plugin should answer at
  once, normally with the error `cancelled`; a result is fine too. If no
  answer comes within 3 seconds, lcmd kills the process, and with it every
  other request it was working on. While a cancelled request has no answer,
  lcmd therefore sends no new one, except what it needs to answer the plugin
  (such as a file of the plugin that is the source of another request).
- When the process ends, or breaks the protocol, all its open requests fail.
  The next request starts it again, after a pause that doubles with each
  failure in a row (from half a second to 30 seconds). After 5 failures in a
  row, each within a minute of its start, lcmd leaves the plugin alone until the
  user asks for it again.
- A plugin without an open request for 5 minutes is stopped.

A plugin must not keep anything in memory that it cannot do without: it can be
stopped between any two requests.

## Limits

| What | Limit |
|---|---|
| Manifest | 64 KiB |
| Payload of a message | 1 MiB |
| Payload of a `partial` message | 256 KiB |
| Payload of a data frame | 256 KiB |
| Credit at the start, per request and direction | 1 MiB |
| Credit used and not given back | less than 512 KiB |
| Nesting of JSON | 100 levels |
| Open requests of lcmd | 32 |
| Open requests of a plugin | 16 |
| Fields of a form | 32 |
| Groups of a form | 32 |
| Choices of a field in the manifest, and values of `suggest` | 64 |
| Choices of a field of `form`, and values of `suggest` | 1000 |
| Entries of `default_when` of a field | 64 |
| Characters of a label | 100 |
| Characters of `help` and of an error at a field | 300 |
| Characters of `ok` of a form | 30 |
| Characters of `text` of a form | 2000 |
| Bytes of a value of one line | 4096 |
| Bytes of a value of several lines | 16,384 |
| Bytes of the settings of a plugin | 65,536 |
| `form` requests of one command | 20 |
| `id` of a member of an archive | 1024 bytes |
| Highest level in `levels` | 1000 |
| Members of an archive | as for lcmd's own types (1,000,000) |
| Entries of a folder of a file system | 1,000,000 |
| Fields of a metadata table | 200 |
| Characters of a text value of metadata | 1024 |
| Items of `command.run` | 10,000, and no more than fit in one message |
| Width or height of a picture of a viewer | 32,768 |
| Pixels of a picture of a viewer | 100,000,000 |
| Data of an `rgba` picture | 512 MiB |
| Data of a `png` picture | 64 MiB |
| Text of a viewer | 64 MiB |
| Markdown of a viewer | 4 MiB |
| Spans of a text of a viewer | 200,000 |
| Columns of a table of a viewer | 64 |
| Rows of a table of a viewer | 10,000 |
| Cells of a table of a viewer | 100,000 |
| Characters of a cell | 1024 |

Everything a plugin returns is treated as untrusted: names, sizes and counts
pass the same checks as those of an archive.

## Versions

A protocol version is one number. New optional members, methods, error codes
and kinds of `provides` do not change it, which is why unknown members are
ignored and unknown methods answered with an error. New message types, frame
kinds or rules do; lcmd then offers several versions in `protocols`, so that old
plugins keep working.

[Forms](#forms), which come with lcmd 1.0.0-beta.3, are such additions, with one exception: a new kind of
field (`choices`) and a second `secret` in a connection form are refused by an older lcmd, and
with them the whole plugin.

Later versions may add values of `browse` and `format`; an lcmd that does not know one shows a
plain text field.

| A plugin uses | An older lcmd |
|---|---|
| `[settings]` | ignores it; there is no settings page and no `settings`, so the plugin must work with its own defaults |
| new keys of a field (`help`, `browse`, `show_if` and the others) | ignores them and shows plain fields; it asks for a hidden `required` field, and sends the `default` also where `default_when` would give another |
| `choices` or a second `secret` in a connection form | refuses the whole plugin and says why on the Plugins page |
| `form` | answers `unknown_method`; use defaults, or say that the command needs lcmd 1.0.0-beta.3 |
| `field`, `setting`, `of` of `password` | ignores them and may give **another** password: never send them without the feature `forms` |
| `field` of an error | ignores it |

So in a connection form that also older versions should take, do not combine `required` with
`show_if`, and give a field with `default_when` no `default` when the older default would be
wrong.

## Reserved names

lcmd ignores kinds of `provides` it does not know; new ones may come in later
versions. Method names without a dot are reserved for the protocol itself.
