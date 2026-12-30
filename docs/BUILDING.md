# Building and testing

How to build, run and test lcmd, and how to build its packages. This page is
for contributors; see also [CONTRIBUTING.md](../CONTRIBUTING.md).

- [Build](#build)
- [Run](#run)
- [Checks](#checks)
- [Tests in a container](#tests-in-a-container)
- [Tests on Windows](#tests-on-windows)
- [Testing cloud storage](#testing-cloud-storage)
- [Windows build environment](#windows-build-environment)
- [Building the packages](#building-the-packages)

## Build

You need Rust 1.95 or newer and, on Linux, GTK 4.18, libadwaita 1.7, VTE 0.80
(GTK 4) and libdav1d 1.3 (the AVIF decoder) or newer. These are the versions of
Debian 13; Ubuntu 24.04 is too old. The `.devcontainer/` folder has a dev
container with everything.

| System | Packages |
|---|---|
| Debian 13, Ubuntu 25.04+ | `sudo apt install build-essential pkg-config libgtk-4-dev libadwaita-1-dev libvte-2.91-gtk4-dev libdav1d-dev` |
| Arch Linux | `sudo pacman -S --needed base-devel rustup gtk4 libadwaita vte4 dav1d` |
| Windows | see [Windows build environment](#windows-build-environment) |

To change the `.ui` layouts you also need `blueprint-compiler`. The generated
files are committed, so a plain build does not need it.

```sh
cargo build --workspace
```

To build and test without VTE:

```sh
cargo build -p lcmd-app --no-default-features
cargo test --workspace --no-default-features   # in a container, see below
```

### Offline build

Dependencies come from crates.io and are locked in `Cargo.lock`. For an offline
build, unpack a release's `lcmd-VERSION-vendor.tar.gz` over its source tree (it
adds `vendor/` and a `.cargo/config.toml` that uses it). From a checkout, do the
same with:

```sh
cargo vendor --locked vendor
cargo build --workspace --release --locked --offline \
  --config 'source.crates-io.replace-with="vendored-sources"' \
  --config 'source.vendored-sources.directory="vendor"'
```

Git does not track `vendor/`.

### Installing from a checkout

```sh
cargo build --release --locked
packaging/linux/install.sh            # ~/.local, or: --prefix /usr/local; --uninstall
```

## Run

These commands open a window. Run them in a container or a headless X session
(`xvfb-run`) if you do not want them to use your desktop.

```sh
cargo run -p lcmd-app -- --version
cargo run -p lcmd-app -- --self-test
cargo run -p lcmd-app -- --screenshot /tmp/lcmd.png
```

`--config-dir DIR` keeps the configuration and session apart from yours.

| Option | What it does |
|---|---|
| `--self-test --scenario navigation` | tests path entry, parent navigation and file watching. Without `--left`/`--right` it makes a private temporary folder and leaves your saved session alone. |
| `--scenario operations` | the same kind of private folder, for file operations |
| `--self-test --scenario marking` | marks, sorting, search and view switching on a fixture folder |
| `--scenario places --screenshot FILE` | captures the Places popover |
| `--scenario trash`, `--scenario empty-trash` | moves the files of the left folder to the trash and captures the trash panel or the Empty trash question. Use an `XDG_DATA_HOME` of its own on the same file system as `--left`. |
| `--scenario full`, `--scenario brief` | with `--screenshot FILE` |

`cargo xtask fixtures DIR` makes a small folder tree to use with `--left` and
`--right`.

The X11 path interaction test, with an isolated configuration:

```sh
env -u WAYLAND_DISPLAY GDK_BACKEND=x11 GTK_A11Y=none GSK_RENDERER=cairo \
  XDG_CONFIG_HOME="$(mktemp -d)" xvfb-run -a python3 crates/lcmd-app/tests/path_click_x11.py
```

The images in `docs/screenshots` come from `docs/screenshots/generate.sh`. Run
it headless, preferably in a container with an empty `/home/user`, so that the
paths in the images are generic, and with no folders of your computer mounted,
which the Places picture would list as drives. The free space below the panels
is made up. The picture of the skins needs ImageMagick:

```sh
cargo build -p lcmd-app
LCMD_DEMO_HOME=/home/user xvfb-run -a -s "-screen 0 1920x1080x24" \
  dbus-run-session -- docs/screenshots/generate.sh target/debug/lcmd docs/screenshots
```

## Checks

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo deny --locked check
cargo xtask release-check
```

`cargo xtask check` runs the generated UI check, the licence check, formatting,
Clippy and `cargo test`. Because it runs the tests, use it only inside the dev
container.

The desktop entry and AppStream data:

```sh
appstreamcli validate --pedantic --no-net data/io.github.mrgryzon.lcmd.metainfo.xml
desktop-file-validate data/io.github.mrgryzon.lcmd.desktop
cargo xtask i18n merge-data /tmp/lcmd-data     # the translated files the packages install
desktop-file-validate /tmp/lcmd-data/io.github.mrgryzon.lcmd.desktop
appstreamcli validate --no-net /tmp/lcmd-data/io.github.mrgryzon.lcmd.metainfo.xml
```

Leave out `--no-net` to also check the screenshot addresses online.

After changing `Cargo.lock`, run `cargo xtask dist-flatpak --update-sources`
and `cargo xtask licenses` (CI fails while these files are out of date). For
other generated files, see [CONTRIBUTING.md](../CONTRIBUTING.md).

## Tests in a container

Do not run `cargo test` on your desktop: tests open windows and use your
session. Use the script, which needs Docker on a host or runs directly in the
dev container:

```sh
tools/test-in-container.sh                             # all normal tests
tools/test-in-container.sh --ignored --filter viewer   # GUI tests with "viewer" in the name
```

It runs the tests under Xvfb with a private D-Bus session and a throwaway HOME,
as a normal user.

| Option | What it does |
|---|---|
| `--ignored` | runs the GUI tests instead, each in its own process |
| `--filter NAME` | only tests whose name contains `NAME` |
| `--minimum` | on Debian 13 with Rust 1.95 (needs Docker) |
| `--jobs N` | `N` test processes at a time; `--jobs 1` runs them one after another in order |
| `--help` | the other options |

By default it runs half as many jobs as processors, at most one per 2 GiB of
free memory and at most 12 (4 for the normal tests). The slowest tests of the
last run start first (`test-times.tsv` in the target folder). The run ends with
the number of jobs and the names of what failed or did not run.

The terminal tests:

```sh
tools/test-in-container.sh --filter gtk_shell_smoke
tools/test-in-container.sh --ignored --filter terminal_window_keeps_shell_and_follows_settings
tools/test-in-container.sh --ignored --filter command_line_shell_and_panels_stay_in_sync
```

The last one uses `bash`. Inside the dev container, set `LCMD_TEST_SHELL` to use
another installed shell.

The debug build keeps line numbers but not variables. To inspect variables in a
debugger, build with `CARGO_PROFILE_DEV_DEBUG=full`.

## Tests on Windows

`tools\test-windows.ps1` builds and runs the tests. Run it from a build shell
as a normal user, not an administrator.

```powershell
. packaging\windows\env.ps1
tools\test-windows.ps1                           # all normal tests
tools\test-windows.ps1 -Ignored -Filter viewer   # GUI tests whose name contains "viewer"
```

| Option | What it does |
|---|---|
| `-Ignored` | the GUI tests, each in its own process with a fresh temporary folder |
| `-Filter NAME` | only tests whose name contains `NAME` |
| `-BuildEnv` | sets up the build shell (`packaging\windows\env.ps1`) first |
| `-NoBuild -TestList FILE` | runs test programs built earlier, also by another user |
| `-Part K/N` | with `-Ignored`: the K-th of N parts of the GUI tests, for N computers at the same time |
| `-List` | with `-Ignored`: prints the names of the tests and runs none |
| `-Handoff FOLDER` | builds, and copies what another computer needs for the GUI tests |

The script first prints the free space of the build drive and warns below
20 GB. Tests that lack what they need (the FAT32 tests without
`LCMD_TEST_FAT32_DIR`) are listed as SKIP and counted apart. A run of the GUI
tests shows the time of each test over 15 seconds and ends with the ten slowest.

The GUI tests take well over an hour one after the other. Two at once on one
desktop fight for the focus and the pointer, so they run at the same time only
on computers of their own, as parts: `-Part 1/4` to `-Part 4/4` are the whole
list together and share nothing. For computers that do not build themselves,
`-Handoff target\gui-handoff` collects the test programs with GUI tests, the
programs built beside them and the translations. Copy that folder over the
`target` folder of a checkout of the same commit at the same path (the programs
hold the paths of the build), then run
`tools\test-windows.ps1 -Ignored -NoBuild -TestList target\gui-test-binaries.txt -Part 1/4`.

The GUI tests need an interactive desktop session: GTK crashes in an ssh
session. On a virtual machine, `tools\run-in-console.ps1` runs a command in the
logged-in test user's session. GitHub's Windows runners are interactive.

Tests that send real key and mouse input use
`crates/lcmd-app/tests/send_input_windows.py` (Python 3 on `PATH` as `python`),
like the XTEST scripts on X11.

## Testing cloud storage

The normal tests contact no cloud service: they use an in-memory store and a
local fake server. To run the file system tests of S3 and Azure Blob against
local emulators:

```sh
tools/cloud-emulators.sh
```

It starts an S3 server (RustFS by default) and Azurite in containers bound to
127.0.0.1, with random credentials, sets the `LCMD_TEST_*` variables and runs
the test. It needs Docker or Podman and prints "skipped" without them. CI does
not run it.

To test against a real account, use one made only for tests: the tests create
and delete folders, containers and shares, whose names start with `lcmd-test-`.
Put the variables as `NAME=value` lines, without quotes, in a file outside the
repository.

| Account | Variables in the file |
|---|---|
| AWS S3 | `LCMD_TEST_S3_ENDPOINT` (`https://s3.<region>.amazonaws.com`), `_REGION`, `_BUCKET`, `_KEY_ID`, `_SECRET` |
| Azure storage | `LCMD_TEST_AZURE_ACCOUNT`, `_KEY` (a shared key), `_ENDPOINT` (`https://<account>.blob.core.windows.net/`), and `_HNS=enabled` only with a hierarchical namespace; no `LCMD_TEST_AZURE_CONTAINER` (it means Azurite) |

```sh
LCMD_TEST_ENV_FILE=FILE tools/test-in-container.sh --cloud --filter s3      # or azure
LCMD_TEST_ENV_FILE=FILE tools/test-in-container.sh --ignored --filter real_s3   # or real_azure
```

The first line tests the file system, the second the window (Connect to server
and the file commands). The script hands the file to the container only and
never prints its values. Without the variables these tests do nothing.

## Windows build environment

lcmd builds on Windows with the MSVC toolchain and GTK 4 from gvsbuild. Run
`packaging/windows/setup-build-env.ps1` as Administrator. It installs Visual
Studio Build Tools, GTK 4 and libadwaita (built with gvsbuild, about an hour),
Rust (stable, `x86_64-pc-windows-msvc`, with Clippy and rustfmt), 7-Zip, the
.NET SDK and the WiX tool. You can run it again safely.

In each build shell, load the environment first:

```powershell
. packaging\windows\env.ps1
cargo build --workspace --locked
```

Build the workspace, not only `lcmd-app`: the command "System menu" needs
`lcmd-shellmenu.exe` in the folder of `lcmd.exe`.

Details, including the installer, are in
[packaging/windows/README.md](../packaging/windows/README.md).

## Building the packages

Every release file can be built locally. The results go to `target/dist/` with
their release names.

| Package | Command | Needs |
|---|---|---|
| `lcmd-VERSION-x86_64-linux.tar.gz` | `cargo xtask dist-tarball` (`--host`: build on this system instead of the Debian 13 container) | Podman or Docker (not with `--host`) |
| `lcmd_VERSION-1_amd64.deb` | `cargo xtask dist-deb [--version X.Y.Z]` | Podman or Docker |
| `lcmd-VERSION-x86_64.AppImage` (+ `-sources.tar`) | `cargo xtask dist-appimage [--sources]` | Podman or Docker |
| `lcmd-VERSION.flatpak`, `lcmd-VERSION-flatpak-sources.tar` | `cargo xtask dist-flatpak --bundle` | `flatpak`, `flatpak-builder`, `elfutils`, the SVG loader of librsvg |
| `lcmd-VERSION-x86_64.msi`, `…-windows-portable.zip`, `…-windows-symbols.zip` | `cargo xtask dist-msi [--version X.Y.Z]` in a Windows build shell | the Windows build environment |
| `lcmd-VERSION-windows-sources.tar` (sources of the libraries in the Windows packages, about 180 MB) | `cargo xtask dist-windows-sources`, on Linux or Windows | `curl` and network access |
| `lcmd-plugin-imap-PLUGINVERSION.zip`, `lcmd-plugin-examples-VERSION.zip`, `lcmd-plugin-totalcmd-PLUGINVERSION-linux-x86_64.zip` | `cargo xtask dist-plugins` on Linux (`--host`: needs the mingw-w64 compilers and both `*-pc-windows-gnu` targets) | Podman or Docker (not with `--host`) |
| `lcmd-plugin-totalcmd-PLUGINVERSION-windows-x86_64.zip` | `cargo xtask dist-plugins` on Windows | also the Rust target `i686-pc-windows-msvc` |
| `lcmd-VERSION.tar.gz`, `lcmd-VERSION-vendor.tar.gz` | `cargo xtask dist-source` | `git`, `tar` |

`--version` of `dist-deb` changes only the package version, for example to test
an upgrade. `lintian` runs during the build.

The programs in every Linux package keep their symbol table and carry no debug
information, so that the backtrace of a crash names the functions. Keep it so:
no `strip` beyond `--strip-debug` on `lcmd` and `lcmd-helper`. The bundled
libraries of the AppImage stay stripped. `packaging/linux/start-test.sh` and the
AppImage smoke test crash the packaged program (`--version > /dev/full`) and
look for lcmd's names in the backtrace. The Windows symbols are in an archive
of their own.

### Arch Linux

See [Arch Linux](guide/installing.md#arch-linux) for the two PKGBUILD files. A
build uses `--frozen` after fetching the locked dependencies.

### AppImage

The AppImage is built in a Debian 13 container, with Cargo offline on vendored
crates (the script runs `cargo vendor --locked` if `vendor/` is missing).

- `cargo xtask dist-appimage` runs `packaging/appimage/build-appimage.sh`. The
  script alone writes `target/appimage/out/lcmd-x86_64.AppImage`, owned by you.
- Podman is preferred; set `LCMD_CONTAINER_RUNTIME=docker` to use Docker.
- The first run downloads packages and tools, so it needs network access. The
  repository is mounted read-only; caches stay under `target/appimage/`.
- `--sources` (or `LCMD_APPIMAGE_SOURCES=1`) also writes the Debian sources of
  the bundled libraries (several hundred MB).
- The build fails if the SVG image loader is missing, and `smoke-test.sh` starts
  the finished AppImage headless.
- `build-in-container.sh` is the part that runs in the container; do not run it
  yourself.

### Flatpak

The manifest targets the GNOME 51 runtime with the stable Rust SDK extension.

```sh
cargo xtask dist-flatpak --update-sources   # after changing dependencies
cargo xtask dist-flatpak                    # build and install for your user
cargo xtask dist-flatpak --bundle           # release files in target/dist/
```

It needs `flatpak` and `flatpak-builder`; the runtime and SDK come from
Flathub. `--update-sources` uses the official `flatpak-cargo-generator.py` if it
is on `PATH` or named by `FLATPAK_CARGO_GENERATOR`. It is required when
`Cargo.lock` has Git dependencies.
