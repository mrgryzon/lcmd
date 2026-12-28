# Translating lcmd

lcmd uses gettext (text domain `lcmd`). The template with every message is
`po/lcmd.pot`; each language is one file `po/<lang>.po`. `po/LINGUAS` lists the
languages that are built and shipped.

## Adding a language

```sh
cp po/lcmd.pot po/pl.po          # pl: the language code (pt_BR for variants)
# edit the header (Language, Language-Team, Plural-Forms, first comment line)
echo pl >> po/LINGUAS            # and add a row to LANGUAGES in crates/xtask/src/i18n.rs
cargo xtask i18n check           # msgfmt -c --check-format, placeholders, headers
LANGUAGE=pl cargo run -p lcmd-app    # the build compiles po/*.po itself; nothing else to do
```

`cargo xtask i18n check` compares the `Language`, `Language-Team` and
`Plural-Forms` headers and the first comment line (`# <Language> translation of
lcmd.`) of every listed catalog with the `LANGUAGES` table in
`crates/xtask/src/i18n.rs` (code, English name, plural rule), and fails for a
language without a row.

gettext ignores the language in the plain `C`/`POSIX`/`C.UTF-8` locale, so a
process needs a real locale (any installed one, e.g. `LC_ALL=en_US.UTF-8`).
When the configured language is not English and the message locale is such a C
locale, lcmd restarts itself once and sets `LC_MESSAGES` to an installed UTF-8
locale (`i18n::wanted_environment`: the language's own, else `en_US`, else any;
found with `locale -a`); a set `LC_ALL` is moved to the other categories. With
no installed locale it stays English and prints a warning on stderr. Windows
is not affected.
`LANGUAGE=pl` selects the language when the environment has no better
information; the setting Preferences > General > Language does the same
(restart needed). `LCMD_LOCALE_DIR=<dir>` points a build to another locale
directory. A build from the repository finds its own catalogs: `build.rs`
compiles every language of `po/LINGUAS` into `$OUT_DIR/locale` (with a small
pure-Rust `.po` to `.mo` compiler, `crates/lcmd-app/build/mo.rs`, so no gettext
tools are needed for it), and `i18n::locale_dir()` uses that directory when
`LCMD_LOCALE_DIR` is unset and `<exe>/../share/locale` has no catalogs
(installed packages are unaffected). `cargo xtask i18n compile [--out DIR]`
uses the same compiler and is meant for packaging. The name of the language in the setting comes from a table in
`crates/lcmd-app/src/i18n.rs` (`native_name`); add the language there.

When the source strings change, update an existing catalog with
`msgmerge --update --no-fuzzy-matching po/pl.po po/lcmd.pot`.

## Rules for messages

- Keep the `{name}` placeholders exactly (names are not translated; they may
  be reordered). `{n}` in plural messages is the count. The check fails for a
  placeholder the English message does not have.
- Plural messages need all forms of the language (`Plural-Forms` header).
- Read the `#.` comments (from `// Translators:` in the code): they explain
  the placeholders and where a text appears. Short, ambiguous words may have
  a context (`msgctxt`).
- Keep markup (`<b>`, `<a href=…>`) and keyboard shortcuts such as `Ctrl+C`
  or `(Esc)` when they appear in a message; use sentence-style capitalization
  as the English text does.
- Messages of errors from the operating system (`No such file or directory`)
  and of external libraries and tools (regular expression parsers, 7-Zip) are
  shown as they are, in English; the sentence around them is translated.

## For developers

New user-visible strings: `gettext("…")`, `ngettext("1 file", "{n} files", n)`,
`pgettext("context", "…")` (from `crate::i18n` in the app, `crate::i18n` in
`lcmd-core`, which re-exports `lcmd-vfs`'s, the one catalog shared by all crates), `_("…")` in Blueprint files and `n_!("…")` for strings in
statics, which are translated with `gettext` where they are displayed. Fill
placeholders with `.fill(&[("name", &value)])` after translating; never build
a sentence from translated pieces. The message must be a literal at the call
(the extractor reads the source). After changing strings run
`cargo xtask i18n extract` and commit `po/lcmd.pot`; CI runs
`cargo xtask i18n check`.

Words of Windows: a message that names the trash (or shows a Unix path as an
example) has a second message for Windows ("Recycle Bin") in the tables of
`lcmd-vfs/src/wording.rs`. `gettext` and `ngettext` look that one up on
Windows, so the call stays as it is; a test there fails for a new message about
the trash without one. A catalog that lacks the Windows message shows its
translation of the other one. A label of a Blueprint file is translated by
GtkBuilder and needs setting again in code (`name_the_recycle_bin` in
`commands/command_surfaces.rs`).

Typed errors of `lcmd-core` (`thiserror`): the `Display` text is the
translation, so the app can show `error.to_string()` inside a translated
sentence. Write `#[error("{}", crate::i18n::gettext("could not open {path}").fill(&[("path", &.0.display())]))]`
(import `Fill`; `.0`/`.field` work as in thiserror) or implement `Display` by
hand. A static reason a variant carries (`invalid("the NTFS boot sector is
missing")`, `ModeParseError::SymbolicChar { expected }`) is marked with
`crate::n_!("…")` where it is written and passed through `gettext` in
`Display` (or where it becomes a `VfsError::InvalidArchive` reason, see
`archive::invalid`). `io::Error` texts that can reach the user are translated
where they are created: `io::Error::other(crate::i18n::gettext("…"))`. Messages
for internal invariants that never reach the user (poisoned locks, impossible
states in `read`/`seek` helpers) stay English. `lcmd-formats/tests/
error_translation.rs` shows how a test installs a catalog.

Desktop entry and AppStream metadata: the strings of `data/*.desktop` (`Name`,
`GenericName`, `Comment`, `Keywords`, also in `[Desktop Action …]` groups) and
of `data/*.metainfo.xml` (`summary`, `name`, description paragraphs and list
items, screenshot captions, keywords, release notes; not elements with
`translate="no"`) are extracted into `po/lcmd.pot` by `cargo xtask i18n
extract` (`xtask/src/i18n_data.rs`) and translated like any message. The
`Keywords` message is the whole list: translate it as a list separated by
semicolons and keep the semicolon at the end. In the metainfo the message is
the element's XML with white space collapsed: keep the tags (`<em>`, `<code>`)
and write `&amp;` for an ampersand. `cargo xtask i18n merge-data OUTDIR` writes
the desktop entry and the metainfo into `OUTDIR` with the translations added
(`Name[pl]=…` keys and a copy of each element with `xml:lang="pl"`), like
`msgfmt --desktop` and `--xml`, without gettext tools. Fuzzy and empty
translations and translations equal to the English text are left out; a
translation with wrong markup or a `Keywords` list without a final `;` is an
error (reported by `cargo xtask i18n check` and by the merge).
`packaging/linux/install-appdata.sh SHARE [--exec PROGRAM]` runs the merge and
installs the two files; every package script uses it instead of copying
`data/`. Validate the result with `desktop-file-validate` and
`appstreamcli validate --no-net` (CI does).

Polkit policy: the `<description>` and `<message>` of
`data/io.github.mrgryzon.lcmd.policy` (the password dialog of administrator
mode) are extracted into `po/lcmd.pot` like the desktop entry strings. The
policy names `gettext-domain="lcmd"`, so polkit translates them at run time
from the installed `share/locale/<lang>/LC_MESSAGES/lcmd.mo`; nothing is merged
into the file.

Packages: every package script installs the catalogs listed in `po/LINGUAS`
into `share/locale` next to `bin` (`packaging/linux/install-locale.sh`; the MSI
build uses `cargo xtask i18n compile`). The package scripts still call `msgfmt`
(GNU gettext); `cargo xtask i18n check` needs it too. With no language listed
nothing is built or installed.
