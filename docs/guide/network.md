# Network places

A folder on a server behaves like a local folder in a panel: you can browse it,
copy files to and from it, rename and delete. This page covers how to connect,
saved locations and passwords, SSH keys, and what works on a server. For S3 and
Azure see [Cloud storage](cloud.md).

- [What you need](#what-you-need)
- [Which client does what](#which-client-does-what)
- [Connecting](#connecting)
- [Saved locations](#saved-locations)
- [Where passwords are kept](#where-passwords-are-kept)
- [SFTP: SSH keys, the SSH agent and host keys](#sftp-ssh-keys-the-ssh-agent-and-host-keys)
- [FTP and FTPS without GVfs](#ftp-and-ftps-without-gvfs)
- [What works on a remote location](#what-works-on-a-remote-location)
- [Permissions on SFTP servers](#permissions-on-sftp-servers)
- [Problems](#problems)

## What you need

### On Linux

lcmd opens most servers through GVfs, the network layer of the desktop. SFTP,
FTP, FTPS and cloud storage also work without it, through lcmd's own clients
(see [Which client does what](#which-client-does-what)). For the rest, install
`gvfs` and the backend of your protocol. On Debian and Ubuntu the package
`gvfs-backends` has them all (`gvfs-smb` for SMB on some systems). Names differ
between distributions.

lcmd offers only the protocols your system or lcmd itself supports. If a
protocol is missing, or connecting fails at once, the GVfs daemon or the backend is not installed.
KDE Plasma does not install `gvfs-backends` by default.

- **AppImage and tarball** use the GVfs of your system.
- **Flatpak** uses the GVfs and backends of your system (the host). SMB,
  WebDAV, NFS and AFP are offered only when the host provides them.

### On Windows

Nothing to install. SFTP, FTP, FTPS and cloud storage work through lcmd's own
clients. SMB, WebDAV, NFS and AFP addresses do not work: they need GVfs. For
Windows shares, use network drives or type `\\server\share` in the path bar (see
[Windows](windows.md#network-and-cloud)).

## Which client does what

| Protocol | Address | Linux | Windows |
|---|---|---|---|
| SFTP (SSH) | `sftp://user@host/path` | GVfs; the built-in SFTP client if you choose it or GVfs lacks SFTP | built-in SFTP client |
| FTP | `ftp://host/path` | GVfs; the built-in FTP client if you choose it or GVfs lacks the protocol | built-in FTP client |
| FTPS | `ftps://host/path` (explicit TLS), `ftpis://host/path` (implicit TLS) | GVfs; the built-in FTP client if you choose it or GVfs lacks the protocol | built-in FTP client |
| SMB (Windows shares) | `smb://server/share` | GVfs | no (use `\\server\share`) |
| WebDAV | `dav://host/path`, `davs://host/path` (encrypted) | GVfs | no |
| NFS, AFP | `nfs://...`, `afp://...` | GVfs, listed only if installed | no |
| Cloud storage | `s3://...`, `azure://...` and others | built in | built in |

WebDAV clouds such as Nextcloud and ownCloud are reached as Secure WebDAV.

On Linux, where GVfs does not serve a protocol (GVfs is not installed, or lacks
that backend), lcmd uses its built-in client without being asked. This is decided
for each protocol. Where GVfs serves it, you can choose the built-in client in
Preferences > Network (both off by default); a switch is shown only where there
is that choice. The change applies to connections made from then on:

- **SFTP: use the built-in client instead of GVfs** (`network.sftp_builtin` in
  `machine.toml`)
- **FTP and FTPS: use the built-in client instead of GVfs**
  (`network.ftp_builtin` in `machine.toml`)

The built-in SFTP client does not support `ProxyJump` or `ProxyCommand`. If you
need them, install the GVfs SFTP backend and leave that switch off.

## Connecting

There are four ways:

1. **Network > Connect to server…** asks for an address. It also lists your
   saved locations. **Save as network location** (with **Remember password**)
   saves what you type.
2. **Type the address in the path bar** (**Ctrl+L**), for example
   `sftp://me@example.org/home/me`.
3. **Places** (**Alt+F1**, **Alt+F2**) lists saved locations and, under
   "Network", the places GVfs finds on your network. It says "No network
   locations found" only when there is nothing to list there at all.
4. From a terminal: `lcmd sftp://me@example.org/home/me`. A running lcmd opens
   the address in a new tab.

![Places, with saved network locations](../screenshots/places.png)

If the server needs a login, a dialog asks for user name, domain (where it
applies) and password. A saved password, or the anonymous login, answers the
server first. If the server rejects it, the dialog opens again with "The saved
login was not accepted." After a password you typed, it says that the server
did not accept the password (or the user name and password). A new password is saved only after the connection
succeeds. **Remember password** is offered for saved locations only: at an
address you typed or restored in a tab, the dialog says that a password is kept
only with a saved location.

"Connection timeout (seconds)" in Preferences > Network (default 30) is how long
lcmd waits for a server before giving up.

## Saved locations

**Network > Manage network locations…** keeps a list of your servers. The
command is also in the command palette, and you can give it a shortcut. Each
location has:

| Field | Meaning |
|---|---|
| **Name** | The name shown in Places |
| **Protocol**, **Host**, **Port**, **Folder** | The server; port and folder are optional. Only protocols your system supports are listed |
| **User name** | Your login |
| **Password** | *Ask every time*, *Remember password* or *Anonymous* |

An SFTP location can also name a [key file](#key-file-per-location), and an FTP
location has an [encoding of file names](#ftp-and-ftps-without-gvfs) under
**Advanced**. The protocols of [plugins](plugins.md#servers-and-places) have
fields of their own.

The buttons add, edit, duplicate and delete a location. A location with a saved
password is deleted after a question; any other goes at once, with
[Undo](customization.md#removing-an-entry-and-undo).
**Test connection** checks that the saved login reaches it. **Connect** (or
**Enter**, or a double click) opens it in the active panel. Saved locations also
appear in Places and in Connect to server.

## Where passwords are kept

Passwords are **never** written to the configuration file in plain text. They
are not in the session file, addresses, command lines, logs or error messages
either. A saved password is never shown again: the form says "••••• saved" and
offers **Remove saved password**, and typing a new one replaces it.

Preferences > Network > "Save passwords of network locations" decides where
passwords go:

| Choice | What happens |
|---|---|
| **Automatic** (default, Linux) | The system keyring (GNOME Keyring, KWallet, KeePassXC and others); in Flatpak through the secret portal. If no keyring is there, or it refuses, or you cancel its question, the password is stored encrypted in the settings instead. lcmd says so and offers **Forget password**. |
| **Encrypted in settings** | Always encrypted in lcmd's settings (`secrets.toml`). |
| **Never store** | lcmd asks every time. |

On Windows lcmd uses no keyring, and a [portable copy](windows.md#passwords)
never does: there the choice is between the last two, and passwords go to the
encrypted settings without a question.

In the keyring, each item is called `lcmd: <name>`, after the location, with the
attribute `application = io.github.mrgryzon.lcmd`. A plugin may keep several
passwords for one place, each as an item of its own, and one for a field of its
[settings page](plugins.md#settings-of-a-plugin). lcmd never lets GVfs save
a password itself.

**The desktop's questions.** A new account, or one that logs in without a
password, may have no keyring or wallet yet. The desktop asks to set one up when
lcmd first saves a password there, not before, and lcmd waits for your answer. A
Flatpak on GNOME is not asked: the password goes to the encrypted settings, and
lcmd says so. A locked keyring asks to be unlocked when a password is read,
saved or removed.

Changing the choice does not move passwords already saved. Renaming or editing a
location keeps its password; deleting it deletes the password.

**How safe is "Encrypted in settings"?** The key is in a separate file,
`credentials.key`, in lcmd's data folder (`~/.local/share/lcmd`, or
`$XDG_DATA_HOME/lcmd`), or next to the configuration with `--config-dir` or
`LCMD_CONFIG_DIR`. This
protects your passwords when someone reads or gets a copy of the settings file
alone (dotfiles, bug reports, backups without the data folder). It does **not**
protect against programs running as you, which can read the key file too. On
Windows the key file is protected only by the permissions of your user profile.
Prefer the keyring where there is one. For USB sticks see
[Portable mode](windows.md#passwords).

If the key file is lost or damaged, lcmd cannot decrypt the saved passwords. It
asks for the password again and offers to forget the saved one. Saving a new one
creates a new key; a damaged key file is kept as `credentials.key.damaged`.

## SFTP: SSH keys, the SSH agent and host keys

With GVfs (the default on Linux), SFTP runs your system's `ssh`. Your SSH agent,
the default key files (`~/.ssh/id_*`) and `IdentityFile`, `AddKeysToAgent` and
the other lines of `~/.ssh/config` work as in a terminal. The built-in client
behaves like `ssh`; the differences are noted below.

An address without a user name takes the `User` of `~/.ssh/config`: with GVfs
the login question has it filled in, the built-in client logs in with it.

### The agent and key passphrases

**The agent comes first.** If an SSH agent (the desktop's, GNOME Keyring,
KeePassXC or `ssh-agent`) holds the key, lcmd asks for nothing.

If a key is not in an agent, lcmd shows a "Key passphrase" dialog that names the
key file:

- **With an agent running**, the dialog has **Add the key to the SSH agent**,
  with **Keep the key**: as long as the agent keeps keys, or 1 hour, 8 hours or
  a day. You can also have the agent ask before each use, like `ssh-add -c`;
  the agent needs an SSH askpass program for that. GNOME's agent cannot ask, so
  lcmd does not offer it there: a key added that way is refused at every use.
  The Windows OpenSSH agent and Pageant have no time limit or confirmation. The
  key is added once the login
  worked, so never with a wrong passphrase. The check is not ticked at first;
  your last answer is kept, and Preferences > Network has it too (**Add SSH keys
  to the agent** and what goes with it, shown while an agent runs). lcmd never
  stores a passphrase while an agent runs.
- **Without an agent**, you can tick **Remember passphrase**. It is kept in the
  keyring, one item per key file (`lcmd: SSH key passphrase for <path>`). This
  needs "Save passwords of network locations" set to Automatic and a working
  keyring. Nothing about an agent is shown.

If the agent holds a key and the login does not work with it, lcmd says so where
it asks for a passphrase or password, or explains the refused login: either the
server does not accept the key, or the agent refused to use it. `ssh-add -d FILE`
takes the key out of the agent.

The built-in client tries, in this order: the agent's keys (on Windows the
OpenSSH agent, then Pageant), the key file of the location, the key files
`ssh -G` reports (without `ssh`: `id_rsa`, `id_ecdsa`, `id_ed25519`), then
password and keyboard-interactive. It honours `IdentitiesOnly`. It asks for a
passphrase only for a key the server accepts. What you typed stays in memory for
reconnecting and is never written to a file.

### Taking back what you allowed

- **A remembered passphrase:** edit a saved SFTP location that uses the key
  (**Manage network locations…**, then **Edit**). A **Remembered key
  passphrase** row names each such key file; its button removes the passphrase
  from the keyring, and lcmd asks again. It is removed for every location that
  uses the key.
- **A key in the SSH agent:** `ssh-add -d FILE` takes it out, `ssh-add -D` all
  keys; a time chosen with **Keep the key** runs out by itself.
- **A host key you trusted:** lcmd only writes it to `known_hosts`, so remove it
  there: `ssh-keygen -R HOST` (`ssh-keygen -R '[HOST]:PORT'` for another port
  than 22). lcmd asks to verify the server again.
- **The line in `~/.ssh/config`** (see below): delete
  `Include ~/.ssh/config.d/lcmd` from it; `~/.ssh/config.d/lcmd` can be deleted
  too. The next connection with a key file asks again, and the location form
  offers the line again. The file as it was before
  is `~/.ssh/config.lcmd-backup`.

### Key file per location

An SFTP location can name a private **Key file** (only the path is saved, never
the key). **Use only this key** (OpenSSH `IdentitiesOnly`, off by default) stops
the agent's keys from being tried. The built-in client simply reads the key
file.

With GVfs, which cannot take a key file as an option, lcmd does this:

- It writes `~/.ssh/config.d/lcmd` (mode 0600) with one `Host lcmd-<id>` block
  for each such location.
- `~/.ssh/config` must include that file, with `Include ~/.ssh/config.d/lcmd`
  at its top. While it does not, the location form shows the line under the key
  file and offers **Add a line to ~/.ssh/config when saving**. The switch is off:
  switch it on to have the line added when you save the location. If the file
  cannot be written, lcmd says so and still saves the location.
- With the switch left off, and for locations saved earlier, the first
  connection asks before adding the line. **Cancel** changes nothing and
  connects nothing.
- Either way the old file is kept as `~/.ssh/config.lcmd-backup`. Nothing is
  offered or asked if your configuration includes the file already (for example
  with `Include config.d/*`).
- Panels, path bar, tabs, history, bookmarks and the session still show and keep
  the real host name. If you remove the key file or the location, they connect
  without the key.
- The block does not add the key to the agent; only **Add the key to the SSH
  agent** in lcmd's passphrase dialog does. An `AddKeysToAgent` line of your own still applies.
- In the Flatpak `ssh` runs on your system, so the path must be a real path
  there. Paths like `/run/user/…/doc/…` from the file chooser are refused: type
  the path (`~/.ssh/…`).

A missing or unreadable key file is explained when the login fails.

### Host keys

The first time you connect to a server, lcmd asks you to verify its host key.
The default answer (**Enter** or **Escape**) refuses. Compare the SHA256
fingerprint with the one the server's administrator gives you, then choose
**Trust and connect**. The key is added to the `known_hosts` file `ssh` uses
(with the host name hashed if `HashKnownHosts` is set). lcmd keeps no host key
list of its own, and a known key connects silently.

**A changed host key is refused.** lcmd warns that someone may be intercepting
the connection, names the `known_hosts` file and line with the old key, and
shows the `ssh-keygen -R HOST -f FILE` command that removes it. Run it only after
the administrator has confirmed the new key. There is no button to accept a
changed key.

With the built-in client:

- It reads `~/.ssh/known_hosts` (on Windows
  `%USERPROFILE%\.ssh\known_hosts`), the system-wide files, and the
  `UserKnownHostsFile`, `HostKeyAlias` and `HashKnownHosts` settings of
  `ssh -G`, including hashed names and `[host]:port` entries.
- A key marked `@revoked` is refused.

With GVfs and OpenSSH 10, GVfs cannot read the fingerprint. lcmd then fetches it
itself with `ssh-keyscan` (not through `ProxyJump` or `ProxyCommand`), and `ssh`
still checks the key when connecting. If that is not possible, or with older
OpenSSH, you see GVfs's own choices, **Log In Anyway** and **Cancel Login**. When
no fingerprint is shown, run `ssh HOST` in a terminal to see it.

### When a login fails

lcmd says why, as far as it can tell: the server did not accept the key, the key
file is missing or unreadable, others may read the key file (`ssh` ignores it;
`chmod 600` fixes it), there is no agent, the agent has no key, or GVfs does not
see the agent.

**GVfs does not see the agent** (every connection asks again). The GVfs service
may lack your session's `SSH_AUTH_SOCK`. lcmd warns about this in the passphrase
dialog and in the error. GNOME and KDE normally set it up. Otherwise run this in
your session's start-up, then log out and in again:

```sh
systemctl --user import-environment SSH_AUTH_SOCK
```

Without systemd use `dbus-update-activation-environment SSH_AUTH_SOCK`. You can
also restart the service with `systemctl --user restart gvfs-daemon`, which
closes its connections. In the Flatpak this warning is not shown.

## FTP and FTPS without GVfs

This section is about the built-in FTP client: on Windows, and on Linux if you
chose it or GVfs does not serve FTP.

**Encryption**

| Address | Encryption |
|---|---|
| `ftp://` | none |
| `ftps://` | TLS asked for after connecting (port 21) |
| `ftpis://` | TLS from the first byte (port 990) |

lcmd never continues without the encryption the address asks for. Plain `ftp://`
encrypts nothing: before a password goes over it, lcmd says (once per server)
that it can be read on the way, and says if the server offers FTPS. Prefer FTPS.

**Login.** Leave the user name empty to log in anonymously.

**Certificates.** If your system does not trust a server's certificate, lcmd
shows it (holder, issuer, names, validity, SHA-256 fingerprint) and waits:

- **Cancel** (the default) refuses it.
- **Trust once** accepts it until lcmd ends.
- **Always trust** remembers its fingerprint. It is offered for saved locations,
  and in Connect to server with **Save as network location** ticked, where it is
  kept only if the connection works and the location is saved.

If a remembered certificate changes, the question says so. Trust it only if you
know why it changed. Edit the location to see or forget a remembered
certificate.

**File names** are read as UTF-8 when the server supports it. If accented letters
look wrong, edit the location, open **Advanced** and choose the encoding of file
names.

**Limits.** Passive mode only: no active mode, no proxies, no copying from
server to server. Up to 3 connections per server, fewer if the server allows
fewer. Servers without `MLSD` give file times that are only good to a day.

## What works on a remote location

| Works | Notes |
|---|---|
| Browsing, sorting, filtering, the quick filter | A large folder is shown while it loads. When reading it fails half way, only the error is shown: press **Ctrl+R** to read it again. An FTP server that lists with `LIST` and leaves out the entries `.` and `..` sends the whole list first |
| Copy and move to and from the server (**F5**, **F6**) | Uploads are written under a temporary name and renamed when complete, so the server must support renaming |
| Rename, delete, new folder | As your server and account allow. Delete is permanent, after a question |
| Open a file (**Enter**) | Over GVfs the desktop's application gets the file's address. A program cannot read the address of a file of the built-in SFTP or FTP client, so lcmd copies the file to a temporary folder and opens the copy, after asking (**Copy and open**). Changes made to the copy are not sent back; to edit a file, copy it to a local folder and back. A file of a cloud drive opens in lcmd's viewer |
| **F3** preview | Only the start of a large file is shown |
| New file (**Shift+F4**) | The file is only created; an editor needs a local path, so copy it to a local folder first |
| [Synchronize folders](synchronize.md) | Either side can be a remote location |
| Bookmarks and history | |

| Does not work | Instead |
|---|---|
| [Search](search.md) | Searches local folders only; copy what you need first |
| [Multi-rename](../MULTI_RENAME.md) | Local folders only; copy the files first |
| Terminal and command line | Commands run in local folders. The shell stays in the last local folder, and the command line refuses commands |
| Things the protocol cannot do (creating links, for example) | Greyed out |
| Automatic refresh on some servers | Press **Ctrl+R** |

What a protocol cannot do is greyed out, with the reason as a tooltip. Links
between a server and another kind of folder, and keeping the times and other
details of files on the server, are not guaranteed.

The right-click menu of items on servers has **Open**, **Open with** (files),
**Rename** and **Delete permanently**, and with the built-in SFTP client also
**Change attributes** (under **More**). With the built-in clients an application
gets a temporary copy.

## Permissions on SFTP servers

With the built-in SFTP client, **Alt+Return** shows the Unix permissions of
files and folders on the server. The Permissions page changes permissions and
the modification time, for one item or several, and for folders with their
contents ("Contained items").

- Owner and group are shown as numbers and cannot be changed.
- Symbolic links are never followed: their permissions stay, and links inside a
  folder do not lead the change elsewhere. A link's own time is changed if the
  server supports it; otherwise the job says so.
- What the server refuses, or accepts only in part, is reported for each item.

Over GVfs (the default on Linux) permissions cannot be changed; the page says so.

## Problems

**A connection drops during a copy or move.** A file that arrives shorter than
it is on the server is an error, never a finished copy. Press **Retry** in the error
question. lcmd connects again, asking for the password if none is saved, and
goes on. It removes the partial file (`.NAME.lcmd-part-…`) once the server
answers again, also when you press Skip or Abort. A GVfs mount that ended with
the server is made again for this, if that needs no question (a saved password
or an SSH key). If the file cannot be removed, the message at the end names it
and its folder. A file that was being replaced keeps its name, or, on a server
that cannot rename over a file, may be left under another name, which the
report gives.

The built-in SFTP client shares one connection per server and user, checks it
every 15 seconds, and reconnects a dropped one at your next action if it can do
so without asking. Otherwise press **Retry** in the panel.

**A tab of a server that is not connected**, for example after a restart, shows
"Not connected". **Connect** (**C**) connects the server, asking for a password
if none is saved.

**A server is slow or does not answer.** The panel shows the folder's name and a
Cancel button; **Esc** goes back, and the other panel keeps working. After a
while it says what it is waiting for. If nothing comes, you get an error page
with **Retry**.

Cancel ends a job on such a server after a few seconds. The report names what
may or may not have been done there, such as a rename. In the window of **New
folder**, **Esc** does the same as Cancel.

| Symptom | Likely reason |
|---|---|
| A protocol is missing, or "connection failed" at once | GVfs or the backend is not installed (in Flatpak: not available on your system). SFTP, FTP and FTPS work without it |
| Asked for the password again after saving it | The server rejected it; enter the right one and tick **Remember password** |
| "Cannot be decrypted" | The key file of the encrypted storage was lost; enter the password again and save it |
| Files appear late or not at all | The server does not announce changes; press **Ctrl+R** |
| A command is greyed out | The server or protocol does not support it; the tooltip says why |
