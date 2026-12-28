# Example plugins of lcmd

Short plugins for programmers, each in a folder of its own, ready to run. They go with
[Writing a plugin](https://github.com/mrgryzon/lcmd/blob/master/docs/PLUGINS.md).
They need Python 3 (standard library only). A plugin is a program with all your rights,
so it is off until you turn it on.

| Folder | What it adds |
|---|---|
| `org.example.folder` | A file system: a folder of the computer, read-only, as a place. |
| `org.example.lines` | Commands on the marked files. |
| `org.example.qoi` | A viewer for QOI pictures. |
| `org.example.sqlite` | A viewer for the tables of SQLite databases. |
| `org.example.text` | Fields of text files. |
| `org.example.txtar` | An archive type, and in `rust` the same plugin in Rust. |

## Install

Unpack the archive (all of it, or single folders) into lcmd's plugin folder:

- Linux: `~/.local/share/lcmd/plugins` (Flatpak:
  `~/.var/app/io.github.mrgryzon.lcmd/data/lcmd/plugins`)
- Windows: `%APPDATA%\lcmd\plugins` (portable: `lcmd-data\plugins`); install Python 3
  from python.org

**Preferences > Plugins > Open plugin folder** creates and shows it. Then choose **Look
for plugins again** there and turn on the plugins you want.

## The Rust example

`org.example.txtar/rust` holds its source and manifest. It uses the crate
`crates/lcmd-plugin` of lcmd's repository, which is not published: build it there with
`cargo build --release -p lcmd-plugin --example txtar`, then put
`target/release/examples/txtar` (`txtar.exe` on Windows) and `rust/plugin.toml` into a
folder `org.example.txtar-rust` of the plugin folder.
