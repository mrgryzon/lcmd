# lcmd-totalcmd

Opens and packs archives in lcmd with packer plugins (WCX) of Total Commander, opens places
such as servers and devices with its [file system plugins](#file-system-plugins) (WFX), and
shows what its [content plugins](#content-plugins) (WDX) know about files. On Windows it loads
`.wcx`, `.wfx` and `.wdx` files and their 64-bit versions (`.wcx64` and so on), on Linux the
ones built for Linux, which Double Commander uses, and those for Windows
[through Wine](#plugins-for-windows-on-linux). It is a
[plugin of lcmd](../../docs/PLUGINS.md) itself, and a sample for programmers.

**A Total Commander plugin is a program with all your rights. Get it from people you
trust.** It runs in a process of its own: that protects lcmd when it crashes or hangs,
not you when it is harmful.

## Installing a plugin

1. Get this program: unpack `lcmd-plugin-totalcmd-<version>-linux-x86_64.zip` or
   `...-windows-x86_64.zip` from [the releases](https://github.com/mrgryzon/lcmd/releases)
   (not into lcmd's plugin folder; its `README.md` says more, and it has the programs for
   Wine and for 32 bits). Or build it (Rust 1.95 or newer): `cargo build --release` in this
   folder. It is then `target/release/lcmd-totalcmd`.
2. Unpack the Total Commander plugin into a folder of its own and run

   ```sh
   lcmd-totalcmd install path/to/folder
   ```

   Without a `pluginst.inf` in the folder, name the file and what it opens:

   ```sh
   lcmd-totalcmd install path/to/some.wcx --suffix .xyz
   ```

   Only packer plugins need `--suffix`:

   ```sh
   lcmd-totalcmd install path/to/some.wfx
   lcmd-totalcmd install path/to/some.wdx
   ```

3. In lcmd open **Preferences > Plugins** and turn it on.

`install` reads the names of the plugin's functions from the file, which tell its kind and
what it can do. It **runs the code of the plugin** once, with your rights, for what only the
plugin can say, and tells you so:

- a content plugin, for the list of its fields,
- a packer plugin that can write archives (or whose functions cannot be read), for what it can
  write. When that fails, archives are read only.

This happens in a process of its own, so that a plugin that crashes or hangs is only an error
message. It has 30 seconds, through Wine 60; `--time-limit SECONDS` changes that.

`install` makes a folder for the plugin in lcmd's plugin
folder, with a copy of the plugin and of this program. `--name` gives it another name,
`--replace` installs a newer version and keeps the settings. `--to` names another plugin
folder, which a portable lcmd and the Flatpak need. To remove a plugin, turn it off and delete
its folder.

With a `pluginst.inf` everything in its folder is copied, except links, as plugins bring
libraries and other files along; at most 2000 files and 512 MiB. Some packages have several
plugins, but `pluginst.inf` names only one: install the others by naming their files, with
`--name` when they are called the same.

### 32-bit plugins

A 64-bit program cannot load a 32-bit library. When a folder has both `x.wcx` and
`x.wcx64`, the one that fits is taken. For a plugin that exists only for 32 bits, build
this program for 32 bits and install with that one; the 64-bit lcmd starts it as well:

```sh
rustup target add i686-pc-windows-msvc
cargo build --release --target i686-pc-windows-msvc
```

### Plugins for Windows on Linux

They run in [Wine](https://www.winehq.org), which has to be installed: Wine 10 and 11 were
tried. lcmd-totalcmd also needs itself built for Windows. Install the mingw-w64 compilers
(`gcc-mingw-w64-x86-64` and `gcc-mingw-w64-i686` on Debian and Ubuntu, `mingw-w64-gcc` on
Arch Linux), then in this folder

```sh
rustup target add x86_64-pc-windows-gnu i686-pc-windows-gnu
cargo build --release
cargo build --release --target x86_64-pc-windows-gnu
cargo build --release --target i686-pc-windows-gnu
cp target/x86_64-pc-windows-gnu/release/lcmd-totalcmd.exe target/release/lcmd-totalcmd.exe
cp target/i686-pc-windows-gnu/release/lcmd-totalcmd.exe target/release/lcmd-totalcmd32.exe
target/release/lcmd-totalcmd install path/to/folder
```

The second one, for 32 bits, is only for plugins that have no 64-bit version. Wine must be
able to run it: that of Arch Linux does, that of Debian and Ubuntu needs the package
`wine32:i386`. Instead of copying them, name the programs with `--windows-program FILE`.
`--wine FILE` uses another Wine than the one in `PATH`.

**Wine is no sandbox.** A plugin for Windows can read, change and delete all your files, as
it finds them on drive `Z:`, and use the network.

- Wine keeps its files in `~/.local/share/lcmd/wine` (a few hundred MB), not in `~/.wine`.
  All plugins share that folder. `install` makes it; delete it to start anew or when you
  use no such plugin any more.
- Nothing appears on the desktop: no menu entries, windows or dialogs. A plugin that wants
  to ask something in a window of its own (some do for the password, instead of asking
  Total Commander) gets no answer, and reading that file fails. Plugins that need .NET do
  not work.
- Wine ends with the last plugin that uses it. While one runs, or for five minutes after
  you last opened such an archive, a few programs of Wine are in the list of processes.
- Paths in a file system plugin are its own and reach it unchanged. The files it reads and
  writes on your computer are temporary ones of lcmd.
- An archive, or a file whose fields are read, with a path Windows cannot express (`:` or `\`
  in a name, a very long path) is given to the plugin under a similar name. A plugin that looks
  for other files next to it does not find them. A file to pack with such a path is refused.
- It does not work in the Flatpak of lcmd, which has no Wine in it.

### Files lcmd opens itself

lcmd looks at a file before it asks plugins. What it recognises (7z, bzip2, disk images
and so on) it opens itself, and there is no way to choose the plugin instead. Files that
end in `.iso`, `.sqfs` or `.squashfs` never reach a plugin; if lcmd cannot open one of
them, install the plugin with another ending (`--suffix .iso2`) and rename the file.
`install` says which endings are concerned.

## Packer plugins

Browsing, viewing, copying out, unpacking, testing and searching, with passwords and
cancelling; [packing and deleting](#packing-and-deleting) with those that can. Plugins with functions for Unicode names are called with those, others with
the old ones; for them the code page of Windows must have the characters of the archive's
name, or the file system short names.

Some files need more time than others:

- lcmd must know the size of a file before it reads it. A plugin for single compressed
  files (bzip2, for example) often does not know it, so the file is unpacked once to list
  the archive and again to read it. The same goes for files a plugin gives no size for.
- A plugin does one thing at a time. A second request waits, or takes over when lcmd is
  slow to read.

What does not work:

- **The plugin's own settings dialog**, for how it packs. It uses its defaults, or what is in
  its settings file. A plugin that opens the dialog by itself when it packs (Imagine does)
  writes no archive.
- **Archives in several volumes**: when the plugin asks for the next one, reading fails.
- **Encrypted files of unknown size.** Finding out the size would need the password.
- Comments and checksums are not shown. Links are not restored.

### Packing and deleting

A plugin that can create archives appears as a type in lcmd's Pack dialog. When it can change
them, files can be copied into its archives, replaced and deleted there. A Total Commander
plugin changes an archive in place, so it works on a copy: lcmd compares the result with what
was asked, and only then takes it in place of the old archive. When the plugin fails, crashes,
is cancelled or loses a file, the old archive stays as it was. The copy needs free space next to
the archive.

The interface has its limits:

- **Names.** A plugin takes files under the names they have on the disk. For files that get
  another name in the archive, or come from many folders, a temporary folder next to the new
  archive has them under the right one, as links to the same data where the file system can
  do that, else as copies. Names Windows does not allow (`a:b`, `nul`, a point at the end) are
  refused with plugins for Windows, and so are, for a plugin without functions for Unicode,
  names its code page does not have. A plugin that changes the names, for example to capital
  letters, does not pass lcmd's comparison.
- **Archives for a single file** (as of bzip2) are made of one file, and cannot be changed
  afterwards. The plugin names the file after the archive, so `a.txt` has to be packed as
  `a.txt.xyz`.
- **Replacing** is adding a file of the same name. If the plugin keeps the old one as well, lcmd
  refuses the result.
- **Encrypting** works with plugins that ask Total Commander for the password; lcmd hands on the
  one you typed, and this program never writes it anywhere. One that asks in a window of its
  own cannot encrypt here.
- Renaming in the archive, links, and empty archives are not possible. Nor is the compression
  level, which the interface does not have.
- Cancelling works when the plugin asks whether to go on. If it does not, it is ended.

## File system plugins

Such a plugin adds one place to lcmd, listed with the network locations under the plugin's
name. At its root are the folders the plugin shows there, often one for each connection.
Browsing, viewing, searching and copying out work with every plugin; copying in, new folders,
deleting, renaming, moving, copying within the place and the time of files work when the
plugin has the functions for them. Copying can be cancelled when the plugin lets it.

Questions of the plugin (a password, yes or no) appear in lcmd's dialogs when lcmd connects:
the first time a folder needs an answer, lcmd says so and offers to connect. When the place is
saved in the network locations, lcmd can keep the passwords, each one that the plugin asks for on
its own, in the keyring or encrypted in its settings; this program never writes them anywhere. An
answer to a question that
came up while a folder was opened counts until the plugin ends, one about a change (such as
"Really delete?") only for that change, which has to be started again.

What does not work, or not as in Total Commander:

- **Windows of the plugin's own**, and all that goes through `FsExecuteFile`: opening the
  settings of a connection, "New connection", properties and commands. A plugin that sets up
  its connections that way has to be set up in Total Commander or Double Commander. Then copy
  its settings to `settings/fsplugin.ini` in the plugin's folder, or wherever that plugin
  keeps them. The [SFTP plugin](#setting-up-the-sftp-plugin) can be set up by hand.
- **Links to folders on a server** are files in the SFTP plugin, which tells where they lead
  only through `FsExecuteFile`. Type the path of the folder to open it.
- **Questions for a text to type**, such as a user name: lcmd has no dialog for them. If the
  plugin suggests an answer, lcmd offers to use that one. Otherwise it says what was asked.
- **Passwords the plugin saves with Total Commander** (`FsCryptProc`): not offered. The plugin
  asks for them, or uses what it has in its own file.
- **Replacing files with a plugin that cannot rename.** Storing a file could fail in the middle
  and leave nothing of the old one, so lcmd refuses: delete the old file first. `install` says
  when that is so.
- **Names with characters** that lcmd cannot show or give back (`/`, `\`, control characters)
  are shown with �. Nothing can be done with these files.
- The interface does not say why a folder could not be opened. When that happens right after
  a password was given, lcmd asks for it again, although something else may be the reason.
- Attributes and Unix permissions are shown but cannot be changed. Resuming, background
  transfers, thumbnails, icons and own columns (`FsContent...`) are not used.

A file whose size the plugin gives as 0 may have any size: many plugins say 0 when they do not
know. For other files the size has to be right, or reading fails.

When a plugin is compressed (with UPX, for example), its functions may not be readable. It can
only read then; `install` says so. `upx -d` on a copy of the plugin helps.

### Setting up the SFTP plugin

The SFTP plugin of Total Commander (`sftpplug`) was tried through Wine, with a server in a
container. Its connections are in `settings/sftpplug.ini` in the folder of the installed plugin
(on Linux `~/.local/share/lcmd/plugins/totalcmd.sftpplug`). Turn the plugin off, write a section
for each connection, and turn it on again:

```ini
[Work]
server=files.example.org:22
user=anna
utf8=1

[With a key]
server=files.example.org:22
user=anna
utf8=1
pubkeyfile=Z:\home\anna\.ssh\id_ed25519.pub
privkeyfile=Z:\home\anna\.ssh\id_ed25519
```

The names in brackets are the folders at the root. The plugin asks for the password, or the one
of the key, and shows the fingerprint of a new server, which it then writes to this file.
Without `utf8=1` it guesses, and may show names with letters such as ą wrongly. Deleting or
renaming a folder at the root does that to the connection. New folders there and "Quick
Connection" do not work, as they need the plugin's own window.

## Content plugins

Their fields are properties of files in lcmd: in custom columns (Preferences > Panels and
layout > Custom columns, "Ready-made"), in Properties, in Multi-rename and templates. lcmd
learns the list of the fields when the plugin is installed. A plugin whose fields depend on its
settings or on other programs has to be installed again (`--replace`) after a change.

| Field of the plugin | In lcmd |
|---|---|
| number without units | a number |
| number, one of whose units is "bytes" | a size, which lcmd shows in any unit |
| number with one unit | a number with that unit |
| number with two to eight units, text with as many forms | one field for each, such as "Length (min)" |
| more units than that | the first one only |
| number with decimal places | a number as above, and "Name (text)" as the plugin writes it |
| date | midnight of that day, in local time |
| time | a text such as 08:15:00 |
| date and time | the moment; the plugin gives it in UTC, lcmd shows local time |
| yes or no, text, one of several | the same |

There is no choice of the unit for a field, as Total Commander has in its columns: use the
field with the unit you want. At most 200 fields are taken, and `install` says when there are
more.

A plugin says in its "detect string" which files it is for. When that asks only for endings
(`EXT="MP3" | EXT="OGG"`), lcmd asks only about those. Otherwise this program looks at each
file as the plugin wants: size, ending, bytes at a place, `FIND` and `FINDI` in the first 8 KiB.
`MULTIMEDIA` is always true and `FORCE` never, as lcmd has no such modes.

Fields that take time are read as well, in the background. A plugin is told to stop when lcmd
no longer needs the answer (`ContentStopGetValue`); one that does not react is ended.

Not used: the full text of files (`ft_fulltext`), fields only for searching or for comparing
files by content, and changing values (`ContentSetValue`).

## All kinds

A plugin can save settings: it is told to use `settings/pkplugin.ini` (packer plugins),
`settings/fsplugin.ini` (file system plugins) or `settings/contplug.ini` (content plugins) in
its folder. Passwords are never written. Viewer (WLX) plugins do not work, and the
messages of this program are in English. A plugin that gives no sign of life for two minutes is
ended; `--patience SECONDS` in the `args` of its `plugin.toml` changes that.

When Windows cannot load a plugin because a library is missing, it is usually the
Microsoft Visual C++ Redistributable, in the version (32 or 64 bits) of the plugin.

## The code

This is a cargo project of its own because lcmd's workspace forbids `unsafe`. Start with
`src/main.rs`, which names the modules. `unsafe` is only in `src/native/`:

- `abi.rs`, `wfx_abi.rs` and `wdx_abi.rs`: the types of the interfaces, with tests of their sizes,
- `wcx.rs`, `wfx.rs` and `wdx.rs`: load a plugin of their kind and have a safe function for each call,
- `library.rs`: what they share,
- `system.rs`: a few functions of the operating system.

`src/wine/` runs the Windows build on Linux: a prefix of its own (`prefix.rs`), and the
frames of the protocol passed on, with the paths of archives and temporary files translated
(`bridge.rs`, `paths.rs`).

`src/packer.rs` answers lcmd for packer plugins, and `src/packing.rs` plans which files go to the
plugin in which call. `src/content.rs` answers for content plugins; `src/fields.rs` makes lcmd's
fields of theirs, and `src/detect.rs` reads detect strings. `src/describe.rs` is the process that
`install` starts to ask a plugin. `src/filesystem.rs` answers for file system plugins.
Of the latter, `src/talk.rs` has the questions and messages, and `src/entries.rs` checks what is
listed. The interface can only list whole folders, so a folder is remembered for a few seconds:
lcmd asks about each file before it reads or writes it.

A plugin written for one thread is called by one thread (`src/worker.rs`). It writes only
to a private folder of each file, under the file's own name if that is harmless and
`member` if not: some plugins look for the file by the name of the target. Everything it returns is checked
like the contents of any untrusted archive. The library is loaded with `libloading` (ISC
licence).

The interfaces are implemented from their public descriptions: "WCX Writer's Reference",
"FS-Plugin Writer's Guide" and "Content Plugin Interface" of Total Commander (<https://www.ghisler.com/plugins.htm>) and the plugin SDK of Double
Commander (<https://github.com/doublecmd/doublecmd>, folder `sdk`).

### Tests

`test_wcx/` is a packer plugin for tests, built in four variants; its archives are JSON
files that also say what goes wrong. `test_wfx/` is the same for file system plugins, with
its files in memory, and `test_wdx/` for content plugins. The tests install it with the command above and run
it with lcmd's real plugin host. From the root of the repository:

```sh
tools/test-in-container.sh --totalcmd
tools/test-in-container.sh --totalcmd-wine
```

The second one runs them with the plugins built for Windows, through Wine, and some more
about Wine. The container has the compilers.
