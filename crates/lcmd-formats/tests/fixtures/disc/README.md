# Disc image fixtures (UDF bridges)

Small UDF bridge images (an ISO 9660 and a UDF file system over the same data)
for the tests of disc image detection (`src/vfs/archive/iso/bridge.rs`) and of
UDF reading through 7-Zip (`src/vfs/archive/udf_format.rs`). Plain ISO 9660
images and damaged ones are written by the tests themselves
(`tests/support/iso_builder.rs`); the UDF trees, which the tests cannot write
themselves, come from `genisoimage -udf`.

Policy:

- Every fixture is made by `generate.sh` (one `fixture_<name>` function each).
  It needs `genisoimage`, `7z` (7zip) and `zstd`
  (`sudo apt-get install -y genisoimage 7zip zstd`, for example in a
  throwaway `debian:13` container). Run `./generate.sh NAME` to remake one.
- Each image is committed compressed with zstd (`FILE.zst`); tests decompress
  it into a temporary folder (`tests/udf_bridge.rs`). Keep them tiny.
- The images are not byte-for-byte reproducible (genisoimage writes the time of
  the run); tests check names, sizes and contents.

Both images hold `README.TXT`, `sources/install.wim` (the numbers 1 to 3000,
one per line: 13,893 bytes), `boot/bcd` and `efi/boot/bootx64.efi`, as a
Windows installation disc does.

| Fixture | File | Holds | Read by |
|---|---|---|---|
| `udf_bridge_stub` | `udf-bridge-stub.iso` | the whole tree in UDF; only `README.TXT` in ISO 9660 (`-hide`), as on Windows installation discs | `tests/udf_bridge.rs` |
| `udf_bridge` | `udf-bridge.iso` | the same tree in ISO 9660 (Rock Ridge, Joliet) and UDF, as on most DVDs | `tests/udf_bridge.rs` |
