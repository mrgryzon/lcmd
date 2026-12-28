"""A sample plugin for lcmd: an IMAP mailbox as folders, and e-mail messages
(.eml) that open like folders. See README.md in this folder.

This file only joins the two halves:

    mailbox_fs.py  the file system "imap": folders and messages
    imap_link.py   talking to the server: TLS, login, errors, answers
    eml.py         the archive type "eml" (one message, also a local file)
    names.py       file names and text from what a message says

This file is part of lcmd (GPL-3.0-or-later).
"""

import lcmd_plugin

import eml
import mailbox_fs


class Imap(lcmd_plugin.Plugin):
    id = "org.example.imap"  # as in plugin.toml
    version = "1.0"
    provides = ("filesystem", "archive")

    def __init__(self):
        self.files = mailbox_fs.Mailbox()
        self.messages = eml.Messages()

    def call(self, request, method, params):
        # The two helper classes have methods of the same names (list, read),
        # so each is an object of its own.
        half = self.messages if method.startswith("archive.") else self.files
        return half.call(request, method, params)


if __name__ == "__main__":
    lcmd_plugin.serve(Imap())
