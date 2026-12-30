# IMAP mailboxes as folders (sample plugin)

A sample plugin for lcmd that is useful as it is: a mailbox on an IMAP server
opens in a panel, mail folders are folders, every message is a file, and a
message opens like a folder with its texts and attachments. Python 3, standard
library only. It is meant to be read and copied; it is not a mail program.

## Install

It needs Python 3 (on Windows, from python.org).

1. Unpack `lcmd-plugin-imap-<version>.zip` from
   [the releases](https://github.com/mrgryzon/lcmd/releases) into lcmd's plugin folder,
   which gives the folder `org.example.imap`:
   - Linux: `~/.local/share/lcmd/plugins` (Flatpak:
     `~/.var/app/io.github.mrgryzon.lcmd/data/lcmd/plugins`)
   - Windows: `%APPDATA%\lcmd\plugins` (portable: `lcmd-data\plugins`)

   **Preferences > Plugins > Open plugin folder** creates and shows it.
2. From lcmd's sources instead: make the folder `org.example.imap` there and copy the
   files of `plugins/examples/imap-python` into it, and `plugins/python/lcmd_plugin.py`.
3. In Preferences > Plugins choose **Look for plugins again** and turn the plugin
   on.
4. Under **Network locations** add a location with the protocol **IMAP mailbox**:
   server, security (TLS, or STARTTLS), user name and password. The port may
   stay empty (993, or 143 with STARTTLS).

There is no unencrypted connection, and the server's certificate must be one the
system trusts. There is no way to accept another one.

**No OAuth.** The plugin logs in with a password only. Providers such as Gmail
need an "app password" made for this in the account's settings; Microsoft 365
does not allow password logins to IMAP, so it does not work.

## What you can do

| In lcmd | In the mailbox |
|---|---|
| Browse, view (F3), copy out | Folders are read with `EXAMINE`, messages with `BODY.PEEK`: nothing changes, not even the "read" mark. |
| Open a message (Enter) | `message.txt`, `message.html`, the attachments, attached messages as `.eml` and `headers.txt`. lcmd opens `.eml` files itself, and does so before it asks a plugin; `eml.py` stays as an example of an archive type. HTML is never rendered or fetched. |
| Copy messages or folders in (F5) | The message is added, byte for byte. |
| New folder (F7) | A mail folder is made. |
| Delete (F8) | The message is **marked as deleted** (see below). |
| Move out (F6) | Copied, then marked as deleted once the target has it. |

Nothing is ever replaced, renamed, edited or removed for good.

### Names

A message is called `<date> <sender> - <subject> [1a2b3c4d5e].eml`. Date, sender
and subject come from the message; the code at the end is made from its
Message-ID, date and size. So the same message has the same name in every
mailbox: copying it again asks what to do about the existing file (skip it;
overwriting is refused). Two equal messages in one folder are numbered `(2)`.

A file copied in under another name (`note.eml`, or a name you typed in the copy
dialog) gets the mailbox's own name in the next listing. lcmd still finds it
under the old name while the plugin runs; after that, copying the same file
again adds a second copy.

Names of mail folders that a file cannot have are written with `%XX` (`a%2Fb`
is the folder "a/b"). A new folder's name cannot contain the server's separator,
usually `/` or `.`.

### Copying messages

- IMAP wants CR LF at the end of each line. A file from your computer with bare
  line feeds is converted (lcmd's **Verify** option then reports a difference);
  a message read from a server is stored exactly as it was.
- A file without a header field at the start is not a message and is refused.
- Read, answered, flagged, draft and the date of arrival go along when the
  message was listed or read by the same plugin process (from one mailbox to
  another, or out and back soon). Otherwise it arrives as read, with the date of
  its `Date` header. Within one account the server copies by itself.
- If the connection breaks or you cancel while the server is taking a message,
  it may or may not arrive. The plugin looks whether it did (after a cancel, the
  next time it looks for a message), so that trying again makes no second one.
  When moving, the source is marked only once the server has confirmed the copy.
  A server that is still storing when it is asked again can end up with two.

### Deleting

F8 sets the IMAP flag `\Deleted`. The plugin never expunges: a mail program does
that and removes marked messages for good, or takes the mark away (the plugin
cannot undelete). lcmd's question says so, with the text of `remove_note` in
`plugin.toml`.

Some servers act on the flag themselves. Gmail by default expunges at once
("Auto-Expunge"), which archives or deletes the message depending on the
account's settings.

Marked messages are not listed, and copying the same message into the folder
again stores a new one. Turn on **Show messages marked as deleted** in
the location to see them, as `... (deleted).eml`; they can be read and copied
out (the copy is not marked).

**Mail folders are never deleted**, because deleting one on the server destroys
its messages, also those only marked. The manifest has no `remove_folder`, so
lcmd refuses to delete or move a mail folder before anything is touched. Copying
folders out works. To delete the messages of a folder, open it and mark them.

## Limits

- Messages up to 100 MiB are opened like folders, up to 256 MiB stored. Depth,
  number of parts and unpacked size of a message are limited.
- A message is downloaded whole before lcmd shows it.
- Messages arriving or expunged by others during a listing may be missed until
  the next one.
- Some servers report sizes that are a little off: sizes in the panel are about
  right, and names may then differ between two servers.
- A server without `AUTH=PLAIN` takes only passwords without accented letters.
- The plugin's messages are in English.

## For programmers

| File | What it shows |
|---|---|
| `plugin.toml` | A file system with a form and an archive type in one plugin. |
| `imap.py` | Joining the two. |
| `mailbox_fs.py` | A `FileSystemPlugin`: listing in parts, stable names, reading, writing, deleting, the password question. |
| `imap_link.py` | TLS, login, cancelling a blocking call, errors in words. |
| `eml.py` | An `ArchivePlugin` over untrusted input. |
| `names.py` | Safe file names from strangers' text. |

The tests are in `crates/lcmd-plugin/tests/` (`imap.rs`, `python/test_imap.py`
and the scripted server `python/fake_imap.py`).
