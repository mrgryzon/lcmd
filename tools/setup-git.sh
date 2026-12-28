#!/bin/sh
# Include the shared git configuration (.gitconfig, commit template .gitmessage)
# in this clone's .git/config. Idempotent; run it once per clone. The dev
# container runs it from postCreateCommand.
#
# The include goes into the repository config in the common git directory,
# which all worktrees share, so it is set once for the main checkout and every
# worktree. include.path is resolved relative to that config file, hence
# "../.gitconfig" is the main checkout's file; commit.template (".gitmessage")
# is resolved against each worktree's own root. If the main checkout does not
# have .gitconfig yet (the branch adding it is not merged), the file of the
# current worktree is included by absolute path instead.
#
# It also tells the GitHub CLI which remote is the repository: with two
# remotes (a local mirror and GitHub) `gh` would otherwise ask, or pick the
# wrong one. `gh repo set-default` needs a login (it queries the API), so the
# key it writes, remote.<name>.gh-resolved = base, is set directly. Remotes are
# never added or changed.
set -eu

top=$(git rev-parse --show-toplevel)
common=$(git rev-parse --path-format=absolute --git-common-dir)

if [ -f "$common/../.gitconfig" ]; then
    path=../.gitconfig
else
    path=$top/.gitconfig
    echo "setup-git: $common/../.gitconfig not found, including $path" >&2
fi

if ! git config --local --get-all include.path | grep -qxF -- "$path"; then
    git config --local --add include.path "$path"
fi
echo "setup-git: shared git configuration included from $path"

# Default repository for `gh`: the remote that points at mrgryzon/lcmd on
# GitHub (any URL style), unless some remote is already marked.
if ! git config --local --get-regexp '^remote\..*\.gh-resolved$' >/dev/null 2>&1; then
    remote=$(git remote -v | awk '$3 == "(fetch)" && $2 ~ /github\.com[:\/]mrgryzon\/lcmd(\.git)?\/?$/ { print $1; exit }')
    if [ -n "$remote" ]; then
        git config --local "remote.$remote.gh-resolved" base
        echo "setup-git: gh default repository: remote $remote"
    fi
fi
