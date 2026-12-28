# lcmd-totalcmd

Lets [lcmd](https://github.com/mrgryzon/lcmd) use plugins of Total Commander: packer
plugins (WCX) open and pack archives, file system plugins (WFX) open places such as
servers and devices, content plugins (WDX) show fields of files.

This archive is not itself a plugin of lcmd, so do not unpack it into lcmd's plugin
folder. Its program makes a plugin of lcmd from each Total Commander plugin you give it.
No Total Commander plugins come with it.

**A Total Commander plugin is a program with all your rights. Get it from people you
trust.** It runs in a process of its own: that protects lcmd when it crashes or hangs,
not you when it is harmful.

## Install on Linux

1. Unpack this archive into a folder where it can stay, for example `~/.local/share/`
   (not into lcmd's plugin folder).
2. Unpack the Total Commander plugin into a folder of its own and run

   ```sh
   ~/.local/share/lcmd-totalcmd/lcmd-totalcmd install path/to/folder
   ```

3. In lcmd open **Preferences > Plugins**, choose **Look for plugins again** and turn
   the plugin on.

Plugins built for Linux (those of Double Commander) need nothing else. Plugins for
Windows run through [Wine](https://www.winehq.org), which has to be installed; the two
`.exe` files of this folder are for that and have to stay next to `lcmd-totalcmd`. For
a 32-bit plugin, Wine needs 32-bit support (Debian and Ubuntu: the package
`wine32:i386`). **Wine is no sandbox.** Plugins for Windows do not work in the Flatpak
of lcmd.

The program needs glibc 2.41 or newer (Debian 13, Ubuntu 25.04), as the other Linux
packages of lcmd do.

With the Flatpak of lcmd, name its plugin folder:
`install --to ~/.var/app/io.github.mrgryzon.lcmd/data/lcmd/plugins path/to/folder`.

## Install on Windows

1. Unpack this archive into a folder where it can stay.
2. Unpack the Total Commander plugin into a folder of its own and run, in that folder
   of this archive,

   ```bat
   lcmd-totalcmd.exe install C:\path\to\folder
   ```

   For a plugin that exists for 32 bits only, use `lcmd-totalcmd32.exe` instead.
3. In lcmd open **Preferences > Plugins**, choose **Look for plugins again** and turn
   the plugin on.

With a portable lcmd, name its plugin folder with `--to ...\lcmd-data\plugins`.

## More

Packer plugins need `--suffix .xyz` when the plugin does not say which files it opens.
`lcmd-totalcmd --help` lists the options; `--replace` installs a newer version and keeps
the settings. To remove a plugin, turn it off and delete its folder in lcmd's plugin
folder.

What works and what does not, and how to set up the SFTP plugin:
<https://github.com/mrgryzon/lcmd/blob/master/plugins/totalcmd/README.md>
