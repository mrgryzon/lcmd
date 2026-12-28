#!/usr/bin/env python3
"""Two commands for lcmd: an example of a plugin that adds commands
(docs/PLUGINS.md). Needs lcmd_plugin.py next to it.

This file is part of lcmd (GPL-3.0-or-later).
"""

import lcmd_plugin


def printable(name):
    """A name as Markdown shows it: its special characters escaped."""
    return "".join("\\" + c if c in "\\`*_[]<>#" else c for c in name)


class Lines(lcmd_plugin.CommandPlugin):
    id = "org.example.lines"  # as in plugin.toml
    version = "1.0"

    def run(self, command):
        if command.id == "markdown":
            lines = [
                "- %s%s" % (printable(item.name), "/" if item.folder else "")
                for item in command.items
            ]
            return {"text": "\n".join(lines) + "\n"}
        count = 0
        for number, item in enumerate(command.items):
            command.request.progress(number, len(command.items), item.name)
            try:
                with item.open() as file:
                    while data := file.read(65536):
                        command.request.check_cancelled()
                        count += data.count(b"\n")
            except OSError as error:
                raise lcmd_plugin.Error("io", "%s: %s" % (item.name, error.strerror))
        return {"message": "Lines: %d" % count}


lcmd_plugin.serve(Lines())
