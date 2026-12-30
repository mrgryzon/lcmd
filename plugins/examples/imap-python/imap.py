"""A sample plugin for lcmd: an IMAP mailbox as folders, with a command that
searches it on the server. See README.md in this folder.

This file only joins the parts:

    mailbox_fs.py  the file system "imap": folders and messages
    search.py      the command "Search on the server" and what it found
    imap_link.py   talking to the server: TLS, login, errors, answers
    names.py       file names and text from what a message says

This file is part of lcmd (GPL-3.0-or-later).
"""

import lcmd_plugin

import mailbox_fs
import search


class Imap(mailbox_fs.Mailbox):
    id = "org.example.imap"  # as in plugin.toml
    version = "1.1"
    provides = ("filesystem", "command")

    def call(self, request, method, params):
        if method == "command.run":
            return search.command(self, lcmd_plugin.Command(request, params))
        return super().call(request, method, params)


if __name__ == "__main__":
    lcmd_plugin.serve(Imap())
