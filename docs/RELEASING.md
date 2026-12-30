# Releasing

How releases of lcmd are made: the workflows that check the code, the steps of a
release and what to check before publishing it. This page is for the
maintainer.

## The workflows

The three workflows are in `.github/workflows/`. Every job has a time limit.

| Workflow | When it runs | What it does |
|---|---|---|
| `ci.yml` | pushes to `master` and pull requests (not when only documents that no test reads change), or by hand | formatting, Clippy, generated files (UI, translations, licences, Flatpak sources), the normal tests on Arch Linux, the Total Commander plugin adapter, the desktop and AppStream files, a Windows type check of `lcmd-vfs`, `lcmd-formats` and `lcmd-core`, `cargo deny` |
| `weekly.yml` | once a week if `master` has an unchecked commit, or by hand | a build on Debian 13 with Rust 1.95, the GUI tests on Debian 13, Clippy, tests and GUI tests on Windows; `cargo deny` runs every week |
| `release.yml` | when a `v*` tag is pushed | builds a release |

On Windows one job lints and builds; then the normal tests and the GUI tests, in
four parts, run at the same time. It caches the built GTK (key:
`packaging/windows/gtk-stack.psd1`). A whole run takes under an hour; without the
cache the first job builds GTK, which adds half an hour to an hour. The summary
of a GUI part names its failed tests.

## Making a release

To release version X.Y.Z:

1. Set `version = "X.Y.Z"` in the root `Cargo.toml` and run `cargo check` to
   update `Cargo.lock`.
2. Add `<release version="X.Y.Z" date="YYYY-MM-DD">` to
   `data/io.github.mrgryzon.lcmd.metainfo.xml`. A version with a suffix is
   written with `~` there (`1.0.0~beta.1`), so that it sorts before the release.
3. Rename the `## Unreleased` heading of `CHANGELOG.md` to
   `## X.Y.Z - YYYY-MM-DD`. This section becomes the release notes.
4. Set `_version=X.Y.Z` in `packaging/arch/PKGBUILD`, and the version in front
   of `.r0.g0000000` in `PKGBUILD-git` (without the `-` of a suffix:
   `1.0.0rc1`).
5. Set the version in the download links of `README.md` (twice in each address).
   They work once the release is published.
6. Run `cargo xtask release-check vX.Y.Z`. It checks that the tag, the metainfo,
   the changelog, the download links, the PKGBUILDs, the plugin versions, the
   desktop entry and the icons agree.
7. Commit, then `git tag vX.Y.Z && git push origin master vX.Y.Z`.

A version with a suffix, such as `v1.0.0-beta.1`, becomes a pre-release.
Each package takes it as older than the release: the `.deb` as `1.0.0~beta.1`,
the Arch package as `1.0.0beta.1`. Windows Installer knows only the numbers, so
the MSI of every beta and of the release say `1.0.0`; each replaces the
installed one, also an older one over a newer one.

## What the release workflow does

It checks the tag again and builds:

- the source and vendor archives;
- the binary tarball, the `.deb`, the AppImage and the Flatpak bundle, with the
  sources of what the last two bundle (see
  [Licence notices in the packages](#licence-notices-in-the-packages));
- the Windows MSI, portable zip and symbols, and the sources of the libraries
  the MSI and the zip bundle;
- the plugin archives.

It then searches all packages for paths of a developer's computer
(`packaging/search-packages.sh`) and starts the Linux packages
(`packaging/linux/start-test.sh`; the AppImage is started while it is built).
Everything goes into a **draft** release with a `SHA256SUMS` file.

The workflow only installs tools and calls repository commands, so you can build
each file locally: see [Building the packages](BUILDING.md#building-the-packages).
The MSI is not code-signed.

## Licence notices in the packages

lcmd is GPL-3.0-or-later (`LICENSE`). Every release attaches the source and
vendored-crate archives it was built from.

`THIRD_PARTY_LICENSES.txt` lists the libraries lcmd links to and every Rust
crate compiled into it, with their licences, source repositories and licence
texts.

- `cargo xtask licenses` generates it from `Cargo.lock`; CI fails when it is out
  of date.
- It is embedded in the program for the About dialog (**About > Details >
  Third-party licenses**, or the link on the **Legal** page): a searchable list
  of the components, each with its licence, source code and licence texts.
- Every package installs it next to `LICENSE`.

Binary packages add the notices of what they bundle:

| Package | Added notices | Sources attached to the release |
|---|---|---|
| Flatpak | the licences of VTE and of the libraries VTE compiles in (`share/licenses/io.github.mrgryzon.lcmd/vte/`) | `…-flatpak-sources.tar` (the VTE source) |
| AppImage | the Debian copyright file of every Debian package it takes files from (`usr/share/doc/<package>/copyright`); a list of those packages and their source versions in `usr/share/licenses/io.github.mrgryzon.lcmd/BUNDLED_PACKAGES.txt`, also shown under **About > Details > Third-party licenses** | `…-x86_64.AppImage-sources.tar` (their source packages) |
| Windows MSI and portable zip | the licence texts of every bundled library (`licenses\`, with `README.txt`) | `lcmd-VERSION-windows-sources.tar` (the source archive of every bundled library, the Rust crates of librsvg, gvsbuild with its patches and recipes; about 180 MB) |

## Checking the draft

1. Check that all files and `SHA256SUMS` are attached, and that the release
   notes are right.
2. Download and try the packages.
3. Keep the Windows symbols archive with the release: crash dumps of this build
   can be read only with it.
4. Publish the draft on GitHub.
