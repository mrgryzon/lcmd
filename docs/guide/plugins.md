# Plugins

A plugin lets lcmd open a type of file it does not know as a folder, reach a
kind of server or place it cannot reach itself, show more about files, or add
commands. It is a program in a folder of its own that somebody wrote. lcmd has
no plugin store and installs none for you.

- [Installing and turning on](#installing-and-turning-on)
- [Using it](#using-it)
- [Settings of a plugin](#settings-of-a-plugin)
- [Total Commander plugins](#total-commander-plugins)
- [When it does not work](#when-it-does-not-work)

## Installing and turning on

The [releases of lcmd](https://github.com/mrgryzon/lcmd/releases) have a few
plugins as separate archives (`lcmd-plugin-…zip`): IMAP mailboxes, examples for
programmers (among them resizing pictures and showing Jupyter notebooks), and a program for plugins of Total Commander. Each has a
`README.md` that says how to install it. No package includes them, and none is
on by itself.

1. Open **Preferences > Plugins** and choose **Open plugin folder**.
2. Copy the folder of the plugin there.
3. Open the page again, or choose **Look for plugins again**.
4. Turn the plugin on. The first time lcmd asks whether you trust it.

**A plugin is a program with all your rights:** it can read, change and delete
your files and use the network. lcmd does not check it. Turn on only plugins
whose source you trust.

Turning a plugin on is remembered for this computer and for the folder the
plugin is in: a plugin of the same name somewhere else is off until you turn it
on. A new version put into the same folder stays on.

The switch keeps your trust: turned on again, the plugin does not ask. To take
the trust back, open the plugin's row and choose **Forget trust**: the plugin
stops, is off, and turning it on asks again.

A plugin may ask questions when it connects, such as whether to trust a
server's certificate, with an answer like "Always trust" that lcmd keeps for the
saved location. To take those answers back, edit the location in **Manage
network locations…** and choose the button of **Remembered answers**: the plugin
asks again the next time it connects.

## Settings of a plugin

A plugin with settings has a **Settings…** row in its row on **Preferences >
Plugins**. The page is there also while the plugin is off, and showing it does
not start the plugin. A change counts at once. **Reset to defaults** puts the
plugin's own values back, with **Undo**. lcmd checks only what the page says,
such as a number's range; the plugin says what else is wrong when it next uses a
value. A password is never shown again: type a new one to replace it, or remove
it. It is kept like the [passwords of network
locations](network.md#where-passwords-are-kept).

Settings and saved passwords stay when a plugin is turned off or removed, so
they are there if it comes back. **Remove saved settings…** on the Plugins page
lists them, also for plugins that are not installed, and removes what you
choose, passwords included. A plugin with the same name gets the same values
once you trust it.

## Using it

The files of the plugin's types open with **Enter**, and you browse, view, copy
out, unpack, test and search them as any archive. What lcmd
recognises itself (a ZIP file under another name, say) it opens itself.

Some plugins also **make and change archives**. Their types are then in the
Format list of the **Pack** dialog, with a compression level and a password if
the plugin has them, and you can copy files into such an archive, create
folders, rename and delete in it. What a plugin cannot do is greyed out, with
the reason. The plugin writes a new archive and lcmd replaces the old one only
after checking it, so an error, a crash or Cancel leaves the archive as it was;
for a moment there must be room for both. Files cannot be moved into or out of
an archive, and one that is inside another archive or on a server is read-only.

### Servers and places

A plugin that is on adds its kinds of places to **Network locations**: choose
one as the protocol of a new location and fill in its form. The location is
saved, edited, duplicated and removed like any other. A kind that needs no
settings is listed in Places without saving anything. A form may have fields
that appear only when another choice needs them, a folded group **Advanced**, a
button that chooses a file or folder, and several passwords, which are all kept
the same way. When the plugin says that a value is wrong, the field is marked
the next time you edit the location.

Opening a place connects to it. When the plugin asks for a password or has a
question (about an unknown certificate, say), lcmd shows it and names the
plugin. A password is kept only if you choose **Remember password**, the same
way as for other locations. When lcmd starts with a panel in a place that needs
a password, the panel says so and offers **Retry**.

A place is shown as `name:/folder`, and can be typed so in the path bar. Panels,
copying, moving, deleting, bookmarks and tabs work there as far as the plugin
allows: where it cannot delete folders, **Delete** and **Move** refuse a
selection with a folder in it, and copying folders out still works. Where a
deleted file is not gone for good, the question before deleting says what
happens instead. Like other network places it is not searched. A file opens
through a temporary copy; changes to that copy are not sent back.

Turning a plugin off takes effect at once: a panel inside one of its archives
goes back to the folder of the archive, and a panel in one of its places goes
back to where it was before. Saved locations stay.

### Fields of files

A plugin can read properties of files that lcmd does not know, such as the
number of lines of a text file or the author of a book. Its fields appear:

- in **custom columns**: in Preferences > Panels and layout > Custom columns make
  a new custom column and pick the field under **Ready-made**; a click on its header sorts
  by it,
- in **Properties** (Alt+Return), on the Details page, in a group with the
  plugin's name,
- in **Multi-rename** and templates, as `entry["plugin.…"]`
  ([Scripting](../SCRIPTING.md#fields-of-plugins)).

Files are read in the background, so a column fills in bit by bit. Only local
files are read: not those on servers or inside archives. Search does not look at
these fields. When the plugin is turned off, its columns stay and are empty.

### Commands

The commands of a plugin that is on are in the command palette
(**Ctrl+Shift+P**) and in the **Plugins** submenu of the main menu and of a
file's context menu (under **More**); the context menu lists only those that fit
what is marked.
Commands that need no file are in the context menu of the folder. Give them
shortcuts in **Preferences > Keyboard**, where the shortcut a plugin
suggests is shown, or add them to the toolbar. A command that does not fit what
is marked is greyed out in the palette; started by a shortcut or a button, lcmd
says why.

A command may first ask what to do in a form: it has the command's title and
says which plugin asks, and what you answered is filled in the next time, except
passwords. **Cancel** ends the command.

A command runs in the job list, where its progress shows and it can be
cancelled. Turning the plugin off cancels and removes its commands; your
shortcuts and buttons come back when you turn it on.

### What the viewer shows

A plugin can show files that lcmd cannot: pictures of further formats, or the
contents of a file as text or a table. Such a view is one more mode of the
viewer (F3) and Quick View, a button with the name the plugin gives it, also
chosen with the keys 5 to 7. A file opens in it, except a picture that lcmd
reads itself; choose another mode and lcmd remembers that for the type, as with
its own modes. Pictures of a plugin can have thumbnails and take part in the
slideshow. It works for files inside archives and on servers too.

In a table, Ctrl+C copies the selected row. If the plugin fails, the status line
says why and the file is shown as without it. When the plugin is turned off, its
views are gone.

## Total Commander plugins

lcmd can read archives with packer plugins (`.wcx`, `.wcx64`) written for Total
Commander, and on Linux with those built for Double Commander, and write them
when the plugin can. File system plugins (`.wfx`, `.wfx64`) add a place with the
plugin's servers or devices. Content plugins (`.wdx`, `.wdx64`) give files
[fields](#fields-of-files). Plugins for Windows work on Linux too when Wine is
installed, but not in the Flatpak. A small program, `lcmd-totalcmd`, makes a
plugin of lcmd from each:

```sh
lcmd-totalcmd install path/to/unpacked-plugin
```

This needs the file `pluginst.inf` in the folder, which most plugins bring.
Without it, name the plugin file itself, and for a packer plugin the ending of
the files it opens, with `--suffix .xyz`.

Installing runs the code of a content plugin, and of a packer plugin that can write
archives, to ask what it offers: install only plugins from people you trust.

Then turn it on as above. The program is not part of the packages: it is one of
the archives of the releases. How to get or build it, what works and what does
not is in
[its README](../../plugins/totalcmd/README.md). Files lcmd opens itself, such as
ISO images, do not go to a plugin.

A file system plugin asks for passwords and confirmations in lcmd's dialogs,
when lcmd connects. Windows of its own, such as those for a new connection, do
not open: set its connections up in Total Commander or Double Commander and copy
its settings.

Such a plugin is a program with all your rights, too. Running it apart from lcmd
protects lcmd when it crashes; it does not protect you from a harmful one. Nor
does Wine: a plugin for Windows reaches all your files there as well.

## When it does not work

The Plugins page says why a plugin cannot be used. One that crashed several
times is not started again until you choose **Try again**; its last output is
shown there.

With the Flatpak package plugins run inside lcmd's sandbox, from
`~/.var/app/io.github.mrgryzon.lcmd/data/lcmd/plugins`.

To write a plugin see [Writing a plugin](../PLUGINS.md). Its samples include one
for [IMAP mailboxes](../../plugins/examples/imap-python/README.md).
