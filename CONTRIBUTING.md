# Contributing to lcmd

lcmd is maintained by one person in their spare time. Bug reports and small
fixes are very welcome. Answers can take a while, and some ideas will be
declined to keep the project manageable.

- **Bugs and ideas:** use the issue forms, after a look at the existing issues
  and the [roadmap](docs/ROADMAP.md). Security problems go through the
  [security policy](SECURITY.md), never through a public issue.
- **Larger changes:** open an issue first, so that we agree on the approach
  before you spend time on it.
- **Translations:** [docs/TRANSLATING.md](docs/TRANSLATING.md) explains how to
  add or correct a language.

## Building and testing

You need Rust 1.95, GTK 4.18, libadwaita 1.7 and VTE 0.80 or newer;
[Building and testing](docs/BUILDING.md#build) lists the packages. The dev
container in `.devcontainer/` has everything.

After cloning, run `tools/setup-git.sh` once (the dev container does it) to use
the project's shared git settings and commit message template. Opening the
folder in VS Code or VSCodium picks up the shared `.vscode/` (recommended
extensions, rust-analyzer, tasks, a debug configuration).

```sh
cargo build --workspace
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
tools/test-in-container.sh                             # all normal tests
tools/test-in-container.sh --ignored --filter viewer   # GUI tests with "viewer" in the name
```

The script needs Docker or the dev container. Do not run `cargo test` on your
desktop: the tests open windows and use your session. Run the GUI tests of the
area you changed, also with `--minimum` (GTK 4.18) after changing dialogs,
layout or key handling.

## Rules for the code

[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) explains the design; start with its
"Design" section.

- Logic goes into `lcmd-core`, and code that reads archives and images into
  `lcmd-formats`, with tests. Neither they nor `lcmd-vfs` and the
  `lcmd-plugin*` crates may depend on GTK, GLib or GIO.
- No `unsafe`; no `unwrap()` or `expect()` outside tests, except for documented
  invariants.
- The interface follows the GNOME HIG: libadwaita widgets, named colours only,
  tooltips on icon buttons, and everything works with the keyboard. Every user
  action is a command with a configurable shortcut.
- Every text the user sees is translatable ("For developers" in
  [docs/TRANSLATING.md](docs/TRANSLATING.md#for-developers)).
- Unpacking archives is security-sensitive: keep the existing checks and add a
  regression test for every new case.
- New behaviour and fixed bugs have tests. Code, comments and texts are in
  English.

Some files are generated; commit them with the change that needs them:

| After changing | Run |
|---|---|
| `crates/lcmd-app/ui/*.blp` | `touch crates/lcmd-app/ui/*.blp && cargo xtask ui` |
| texts the user sees | `cargo xtask i18n extract` |
| `Cargo.lock` | `cargo xtask dist-flatpak --update-sources`, `cargo xtask licenses` and `cargo deny --locked check` |

## Pull requests

Branch from `master` and keep a pull request to one topic. Write commit messages
with a short imperative summary ("Keep the viewer fast on long lines") and a
body that says why. If users notice the change, add a line under
`## Unreleased` in [CHANGELOG.md](CHANGELOG.md) (create the heading if it is
missing) and update the documentation.

By contributing you agree that your contribution is licensed under
GPL-3.0-or-later, like the rest of the project (see [LICENSE](LICENSE)).
