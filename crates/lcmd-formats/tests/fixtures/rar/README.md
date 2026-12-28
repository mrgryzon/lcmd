# RAR fixtures

`gen_fixtures.py` and `make_volumes.sh` make most of them (see their headers). The
`dos-*` files come from the DOS `RAR.EXE` 2.01 of 22 February 1997 (the format of RAR 1.5 to
2.x), run under DOSBox 0.74 and DOSBox-X in an unprivileged container, on synthetic content
(`tests/rar_dos.rs` lists it): `DATA.BIN` (3000 random bytes), `README.TXT`, `DOCS/GUIDE.TXT`,
`DOCS/SUB/DEEP.TXT`. Names are upper-case 8.3 names; the host OS of the members is MS DOS.

| File | Made with |
|---|---|
| `dos-plain.rar` | `RAR a -r -ep1` |
| `dos-solid.rar` | `-s` |
| `dos-enc.rar` | `-pSECRET` (RAR 2.x encrypts the data, not the names) |
| `dos-sfx.exe` | `-sfx` (the DOS module built into `RAR.EXE`, 8.9 KB) |
| `dos-vol.rar`, `.r00` to `.r02` | `-m0 -v1k` (old naming: `.rar`, `.r00`, ...) |
| `dos-vsfx.exe`, `.r00` to `.r03` | `-m0 -v1k -sfx` |
| `dos-cp437.rar` | `D<0x88>R` (folder), `D<0x88>R\<0x87><0x81>.TXT`, `A<0x88>B.TXT`, `PLAIN.TXT`: OEM code page 437 |
| `dos-cp852.rar` | `CZ<0x9F>.TXT`, `<0x88><0xA2>.TXT`: OEM code page 852 |

The two code page archives are read in `tests/rar_dos.rs`: 7-Zip for Linux lists
their names as the stored bytes, which lcmd decodes with `archives.zip_name_encoding` (CP437:
`DêR\çü.TXT`, `AêB.TXT`; CP852: `CZč.TXT`, `łó.TXT`), and `unrar` for Linux cuts a name at its
first high byte, so with `unrar` alone they are refused. Contents: `DêR\çü.TXT` `two\r\n`,
`AêB.TXT` `one\r\n`, `PLAIN.TXT` `plain\r\n`, `CZč.TXT` `cs2\r\n`, `łó.TXT` `cs\r\n`.

`case-twins.rar` holds `a.txt` (`lower`) and `A.txt` (`UPPER!`), made with WinRAR's `Rar.exe`
on Windows: `Rar a case-twins.rar a.txt n1.txt`, then `Rar rn case-twins.rar n1.txt A.txt`. It
is unpacked in `fileops/ops/archive/conflicts_tests.rs` of `lcmd-core`.

`rar4-twins.rar` and `rar5-twins.rar` (`gen_fixtures.py`, `twins`) hold names that `unrar` for
Windows takes for one another; `tests/rar_case.rs` reads them with every tool installed.
