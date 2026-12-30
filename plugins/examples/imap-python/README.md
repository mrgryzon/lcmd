# IMAP mailboxes as folders (sample plugin)

A sample plugin for lcmd that is useful as it is: a mailbox on an IMAP server
opens in a panel, mail folders are folders, every message is a file, and the
server can be searched. Python 3, standard library only. It is meant to be read and copied; it is not a mail program.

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
   server, security (TLS, or STARTTLS), port, user name and password. lcmd
   fills in the port for the chosen security (993, or 143 with STARTTLS); it may
   also stay empty.

There is no unencrypted connection. If the system does not trust the server's
certificate, lcmd shows the server, the reason and the certificate's SHA-256
fingerprint and asks: connect once, always trust this certificate, or cancel.
Say yes only if the fingerprint is the server's: ask whoever runs it. The password
is sent only after your answer. "Always" is kept with the location, for this
server, port and certificate; another certificate is asked about again.

This plugin's forms, settings and search need lcmd 1.0.0-beta.3 or newer. With
an older lcmd a server with such a certificate cannot be used.

**No OAuth.** The plugin logs in with a password only. Providers such as Gmail
need an "app password" made for this in the account's settings; Microsoft 365
does not allow password logins to IMAP, so it does not work.

## What you can do

| In lcmd | In the mailbox |
|---|---|
| Browse, view (F3), copy out | Folders are read with `EXAMINE`, messages with `BODY.PEEK`: nothing changes, not even the "read" mark. |
| Open a message (Ctrl+Page Down) | lcmd opens e-mail messages itself: the text, headers and attachments. |
| **Search on the server** (command palette) | The messages that have the text, as a folder. |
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

In the plugin's settings (**Preferences > Plugins**) **Message names**
can be set to the subject alone.

A file copied in under another name (`note.eml`, or a name you typed in the copy
dialog) gets the mailbox's own name in the next listing. lcmd still finds it
under the old name while the plugin runs; after that, copying the same file
again adds a second copy.

Names of mail folders that a file cannot have are written with `%XX` (`a%2Fb`
is the folder "a/b"). A new folder's name cannot contain the server's separator,
usually `/` or `.`.

### Searching on the server

Open a folder of the mailbox and run **Search on the server**. Give the text, look
in this folder or also in those inside it, and optionally a date (messages the
server received since then). The text field suggests senders of messages listed
before. The server searches headers and text, the way it likes: how it matches
words and accented letters differs between servers.

The result opens as a folder of at most 1000 messages (the newest of each folder
first). It can be read, viewed and copied out, not changed. Its name holds the
search, so it works again after the plugin was stopped, and searches again each
time it is listed. The text reaches the server as counted bytes (a "literal"),
never as part of a command.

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

- Messages larger than 256 MiB are listed, but cannot be opened, copied out or
  copied in. The settings of the plugin change the limit.
- A message is downloaded whole before lcmd shows it.
- Messages arriving or expunged by others during a listing may be missed until
  the next one.
- Some servers report sizes that are a little off: sizes in the panel are about
  right, and names may then differ between two servers.
- A server without `AUTH=PLAIN` takes only passwords without accented letters.
- The plugin's messages are in English.
- The archive type for `.eml` files that this sample had is gone: lcmd opens
  messages itself.

## For programmers

| File | What it shows |
|---|---|
| `plugin.toml` | A file system with a form, a command and a settings page in one plugin; a group "Advanced" and a default that follows another field. |
| `imap.py` | Joining the file system and the command. |
| `mailbox_fs.py` | A `FileSystemPlugin`: listing in parts, stable names, reading, writing, deleting, the password question, a question about an unknown certificate. |
| `search.py` | A command with a form (date, suggestions, a field's error) that opens a folder; input that reaches a server. |
| `imap_link.py` | TLS, login, cancelling a blocking call, errors in words. |
| `names.py` | Safe file names from strangers' text. |

The tests are in `crates/lcmd-plugin/tests/` (`imap.rs`, `python/test_imap.py`
and the scripted server `python/fake_imap.py`).
