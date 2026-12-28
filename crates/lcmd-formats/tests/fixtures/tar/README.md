# TAR fixtures

Archives written by GNU tar, one per header format, for the tests of plain
TAR detection (`tests/tar_detection.rs`): each must open by its content, also
under a name that is not a TAR name. Archives of other shapes (links, owners,
nesting) are built by the unit tests with the `tar` crate
(`src/vfs/archive/tests.rs`).

| File | Made with | Holds |
|---|---|---|
| `v7.tar.zst` | `tar --format=v7` | `readme.txt`, `folder/`, `folder/inner.txt` |
| `ustar.tar.zst` | `tar --format=ustar` | the same |
| `gnu.tar.zst` | `tar --format=gnu` | the same and a file with a 151-byte name (`././@LongLink`) |
| `pax.tar.zst` | `tar --format=pax` | the same as `gnu.tar` (a PAX `path` record) |

`generate.sh` makes them (GNU tar and zstd; byte-for-byte reproducible:
fixed times and owners, sorted names).
