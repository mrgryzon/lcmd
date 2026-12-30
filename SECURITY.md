# Security policy

## Supported versions

Only the latest release of lcmd receives security fixes. Please check that a
problem still exists in the latest release (or in `master`) before you report
it.

## Reporting a vulnerability

Please do not report security problems in public issues or discussions.

- Use GitHub private vulnerability reporting: open the repository's Security
  tab, choose "Report a vulnerability" and describe the problem; or
- send an e-mail to github@pg.gryzon.net.

Include the lcmd version (`lcmd --version`), how you installed it, the steps to
reproduce the problem and, if possible, a minimal sample file or archive. You
should get an answer within a few days; we will agree on a disclosure date
with you and credit you in the release notes unless you prefer otherwise.

## What is security-relevant

These areas handle untrusted input and deserve extra care:

- Archive extraction and browsing (path traversal, symlinks, permissions,
  decompression bombs; the checks live in
  `crates/lcmd-core/src/fileops/ops/archive/`), including the external tools used
  for RAR and 7z.
- Path handling in copy, move, delete and rename operations.
- The check for new releases on Windows, which reads an answer from GitHub. It
  downloads and installs nothing.
- Remote locations and GVfs mounts, saved network locations and the handling of
  passwords.
- Opening files with external applications, the embedded terminal and the
  command line.

Bugs that need an already compromised account or a hostile local configuration
file are usually not vulnerabilities; report them as ordinary issues.
