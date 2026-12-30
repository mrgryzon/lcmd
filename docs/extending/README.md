# Extending lcmd

How to make lcmd do more than it does out of the box: from a setting to a
plugin of your own. Each part below has a small example and a link to the full
page.

- [Which one do I need?](#which-one-do-i-need)
- [Where the files go](#where-the-files-go)
- [Preferences](#preferences)
- [User commands](#user-commands)
- [Expressions](#expressions)
- [Skins](#skins)
- [Plugins](#plugins)
- [Total Commander plugins](#total-commander-plugins)

## Which one do I need?

| I want to… | Use | Programming needed? |
|---|---|---|
| Change keys, buttons, colours of names, views | [Preferences](#preferences) | No |
| Run my program or script on the marked files | [User commands](#user-commands) | No for a program; a little Rhai for a script |
| Show my own value in a column, or build new file names | [Expressions](#expressions) | One-line Rhai |
| Change how lcmd looks | [Skins](#skins) | No; CSS if you want more |
| Open a new kind of file or server, or add viewers, fields or commands | [Plugins](#plugins) | Yes, for example Python or Rust |
| Use a plugin made for Total Commander | [The adapter](#total-commander-plugins) | No |

There is no central collection of skins or plugins. You get them from the
people who make them.

## Where the files go

**Settings and skins** are in lcmd's configuration folder:

| System | Configuration folder |
|---|---|
| Linux | `~/.config/lcmd/` |
| Flatpak | `~/.var/app/io.github.mrgryzon.lcmd/config/lcmd/` |
| Windows | `%APPDATA%\mrgryzon\lcmd\config\` |
| [Portable](../guide/windows.md#portable-mode) | `lcmd-data` |

**Plugins** are in the plugin folder, which is a different one:

| System | Plugin folder |
|---|---|
| Linux | `~/.local/share/lcmd/plugins/` |
| Flatpak | `~/.var/app/io.github.mrgryzon.lcmd/data/lcmd/plugins/` |
| Windows | `%APPDATA%\lcmd\plugins\` |
| Portable | `lcmd-data/plugins/` |

To try things without touching your own settings, start
`lcmd --config-dir DIR` with an empty folder.

If you edit a settings file by hand, close lcmd first. See
[The configuration files](../guide/customization.md#the-configuration-files).

## Preferences

Most changes need only **Preferences** (**Ctrl+,**), and they apply at once.
For example, to show log files in orange, add a rule under **Appearance >
Entry coloring rules**, or write it into `settings.toml`:

```toml
[[color_rules]]
mask = "(?i)*.log;*.tmp"
css_class = "entry-color-warning"
```

If `settings.toml` has a line `color_rules = []` (older versions wrote one),
delete it first; the same goes for `user_commands = []` below.

To test it, open a folder that has a `.log` file.

Full page: [Customizing lcmd](../guide/customization.md).

## User commands

A user command runs a program or a script. It appears in the command palette
and can have a shortcut and a toolbar button. Add one in **Preferences > User
commands**, or in `settings.toml`. This one shows the SHA-256 sums of the
marked files on Linux:

```toml
[[user_commands]]
id = "sha256"
title = "SHA-256 of the marked files"
program = "sha256sum"
arguments = ["{marked}"]
show_output = true
```

On Windows use `program = "certutil"` with
`arguments = ["-hashfile", "{path}", "SHA256"]`, which takes the file under the
cursor. In the Flatpak a command runs inside the sandbox and does not see the
programs installed on your system.

To test it, press **Test run** while you edit the command, or mark files and
choose it in the command palette (**Ctrl+Shift+P**).

Full pages: [User commands](../guide/customization.md#user-commands) and, for
scripts, [User command scripts](../SCRIPTING.md#user-command-scripts).

## Expressions

lcmd uses the [Rhai](https://rhai.rs/book/) language for small expressions.
They cannot reach your files or the network.

**A custom column.** Open **Preferences > Panels and layout > Custom columns >
New custom column…**, give it a title and type this template:

```text
{fmt_size(size)}
```

The preview shows the result for the files near the cursor. Choose the views
that show the column, then press **Add**. It is saved in `settings.toml`.

**A new file name.** Mark files, press **Ctrl+M** and type this as the name
mask. It puts the date of the file before its name:

```text
[=format(modified, "%Y-%m-%d")]_[N]
```

`report.pdf` becomes `2023-11-14_report.pdf` if it was changed on that day. The
list shows every new name before you press **Rename**.

Full pages: [Custom columns](../guide/customization.md#custom-columns),
[Expressions and templates](../SCRIPTING.md) and
[Multi-rename](../MULTI_RENAME.md).

## Skins

A skin is a folder in `skins` inside the configuration folder. **Preferences >
Appearance > Open skins folder** creates and shows it. Make a folder `sand`
there, with a file `skin.toml`:

```toml
accent = "#b5480f"
[light]
window_bg = "#f4ecd8"
```

To test it, choose "sand" in **Preferences > Appearance > Skin**. lcmd shows
every change you save. What is wrong with a skin is listed there under
"Problems in the skin". To give a skin to others, compress its folder; they add
it with **Add skin…**.

Full page: [Skins](../guide/skins.md).

## Plugins

A plugin is a program of its own that lcmd starts and talks to. It can add
types of archives, kinds of servers or places, viewers, fields for columns and
commands.

**A plugin runs with all your rights:** it can read, change and delete your
files and use the network. lcmd does not check it. Turn on only plugins whose
source you trust.

The smallest one to try is
[`lines-python`](../../plugins/examples/lines-python), which adds the commands
"Count lines" and "List as Markdown". It needs Python 3.

1. Make the folder `org.example.lines` in the plugin folder. **Preferences >
   Plugins > Open plugin folder** shows where that is.
2. Copy into it `plugin.toml` and `lines.py` from the example, and
   [`lcmd_plugin.py`](../../plugins/python/lcmd_plugin.py).
3. In **Preferences > Plugins** choose **Look for plugins again** and turn the
   plugin on.
4. Mark some text files and run **Count lines** from the command palette.

If it fails, the Plugins page says why and shows the last lines the program
wrote to standard error.

Full pages: [Writing a plugin](../PLUGINS.md), the
[Plugin protocol](../PLUGIN_PROTOCOL.md), more
[examples](../../plugins/examples/README.md), and for users
[Plugins](../guide/plugins.md).

## Total Commander plugins

The program `lcmd-totalcmd` makes a plugin of lcmd from a packer (WCX), file
system (WFX) or content (WDX) plugin. It is not part of the packages: get it
from [GitHub Releases](https://github.com/mrgryzon/lcmd/releases) or build it.
Unpack the Total Commander plugin into a folder of its own, then run:

```sh
lcmd-totalcmd install path/to/folder
```

This needs the file `pluginst.inf` in the folder, which most plugins bring.
Without it, name the plugin file itself, and for a packer plugin the ending of
the files it opens:

```sh
lcmd-totalcmd install path/to/some.wcx --suffix .xyz
```

It puts the new plugin into your plugin folder. For the Flatpak and a portable
copy, name that folder with `--to`. Then turn the plugin on in **Preferences >
Plugins**, and test it: open a file or place it is for. Installing can run code
of the plugin, so use only plugins from people you trust.

Full page: [lcmd-totalcmd](../../plugins/totalcmd/README.md), which says what
works and how to run plugins for Windows on Linux.
