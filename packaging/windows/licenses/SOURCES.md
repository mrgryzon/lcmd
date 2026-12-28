# Licence texts of the Windows packages

The texts that gvsbuild's GTK tree does not have, copied unchanged from each
library's own source. The source archives are the ones gvsbuild 2026.12.0 builds
from, checked against the SHA-256 sums of its recipes. The table of libraries,
with the address of every archive, is in `crates/xtask/src/msi_licenses.rs`;
`cargo xtask dist-msi` fails when a text is missing.

| File | Taken from |
|---|---|
| `cairo/COPYING-LGPL-2.1`, `cairo/COPYING-MPL-1.1` | cairo 1.18.6, the files of the same name |
| `cairo/COPYING-cairo-script` | cairo 1.18.6, `util/cairo-script/COPYING` |
| `dav1d/COPYING` | dav1d 1.5.5, `COPYING` |
| `freetype/LICENSE.TXT`, `freetype/FTL.TXT` | FreeType 2.15.0, `LICENSE.TXT` and `docs/FTL.TXT` |
| `gettext/COPYING.LIB` | gettext 0.21, `gettext-runtime/intl/COPYING.LIB` |
| `graphene/LICENSE.txt` | Graphene 1.10.8, `LICENSE.txt` |
| `gtk4/COPYING-timsort`, `gtk4/COPYING-roaring` | GTK 4.24.2, `gtk/timsort/COPYING` and `gtk/roaring/COPYING` |
| `harfbuzz/COPYING-ms-use` | HarfBuzz 15.2.0, `src/ms-use/COPYING` |
| `hicolor-icon-theme/COPYING` | hicolor-icon-theme 0.18, `COPYING` |
| `libxml2/Copyright` | libxml2 2.15.4, `Copyright` |
| `pcre2/LICENSE-sljit` | PCRE2 10.50, `deps/sljit/LICENSE` |
| `tiff/LICENSE.md` | libtiff 4.7.2, `LICENSE.md` |
| `zlib/LICENSE` | zlib 1.4, `LICENSE` |
| `librsvg/crates.txt` | generated: `cargo xtask licenses --librsvg DIR`, with `DIR` the unpacked librsvg 2.63.5 |

The crate `selectors` inside librsvg ships no licence file. Its sources name the
Mozilla Public License 2.0; `crates/xtask/licenses/crates/selectors.txt` is that
text from <https://www.mozilla.org/media/MPL/2.0/index.txt>.

## After a change of the GTK stack

Take the versions and archives from gvsbuild's recipes, update the table and the
files here, and regenerate `librsvg/crates.txt`. A test of `xtask` fails while
the table is for another gvsbuild than `gtk-stack.psd1`.

The table also has each archive's file name and SHA-256 sum, which
`cargo xtask dist-windows-sources` checks its downloads against:

- take the sum from the `hash` of the recipe, not from a downloaded file;
- the file name is the recipe's `archive_filename`, else the end of its
  `archive_url`;
- set `GVSBUILD_SHA256` in `crates/xtask/src/windows_sources.rs` to the sum the
  Python Package Index publishes for `gvsbuild-VERSION.tar.gz`;
- look for libraries gvsbuild now links statically or builds as a subproject:
  their source must be in the archive too.

Then run `cargo xtask dist-windows-sources`.
