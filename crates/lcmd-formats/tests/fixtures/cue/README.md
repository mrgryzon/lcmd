# CD image fixtures (CUE sheets and BIN track files)

Small CD images for the tests of the CUE/BIN reader (`src/vfs/archive/cue/`,
`src/vfs/archive/cue_format.rs`). The ISO 9660 data comes from `genisoimage`;
`generate.sh` turns it into raw CD sectors and writes the audio with a short
Python script (no CD tool writes raw sectors without a drive). Hostile sheets
(paths in `FILE`, missing files, overlapping or descending indexes, too many
tracks, non-UTF-8 text) are written by the unit tests themselves
(`src/vfs/archive/cue/tests.rs`), as are corrupt sectors (proptests).

Policy:

- Every fixture is made by `generate.sh` (one `fixture_<name>` function each).
  It needs `genisoimage` (`sudo apt-get install -y genisoimage`), `python3` and
  `zstd`. Run `./generate.sh NAME` to remake one.
- Each file is committed compressed with zstd (`FILE.zst`); tests decompress
  them next to each other into a temporary folder (`tests/cue.rs`). Keep them
  tiny (a few KB).
- The images are not byte-for-byte reproducible (genisoimage writes the time of
  the run); tests check names, sizes and contents.

All data tracks hold the volume `LCMD CUE` (Rock Ridge and Joliet):
`README.TXT` ("hello from a cue sheet"), `docs/Long file name.txt` and
`docs/numbers.txt` (the numbers 1 to 3000, one per line). Audio is a 441 Hz
sine wave (16-bit stereo, 44.1 kHz; the right channel at half the left).

| Fixture | Files | Holds | Read by |
|---|---|---|---|
| `mode1_2048` | `mode1-2048.cue`, `mode1-2048.bin` | one MODE1/2048 track: the ISO image itself | `tests/cue.rs` |
| `mode1_2352` | `mode1-2352.cue`, `mode1-2352.bin` | one MODE1/2352 track (sync, header, data, zero EDC/ECC) | `tests/cue.rs` |
| `mode2_2352` | `mode2-2352.cue`, `mode2-2352.bin` | one MODE2/2352 track (CD-ROM XA Form 1); unquoted name, lowercase `file` | `tests/cue.rs` |
| `mixed` | `mixed.cue`, `mixed.bin` | MODE1/2352 data, a 150-sector pregap (`INDEX 00`), audio tracks of 20 and 10 sectors; disc and track `TITLE`/`PERFORMER` | `tests/cue.rs` |
| `split` | `split.cue`, `Split (Track 1).bin`, `split (Track 2).bin` | one file per track; the data file's name differs in case from the sheet | `tests/cue.rs` |
| `motorola` | `motorola.cue`, `motorola.bin` | audio only, big-endian samples (`MOTOROLA`): the sine of `mixed` track 2, then 10 sectors | `tests/cue.rs` |
| `wave` | `wave.cue`, `wave.wav` | audio only, a `WAVE` track file with a `LIST` chunk before its data | `tests/cue.rs` |
