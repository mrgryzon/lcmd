"""Jupyter notebooks (.ipynb) in lcmd's viewer, and some fields about them. See
docs/PLUGINS.md.

A notebook is a JSON file that anyone could have made: everything in it is taken
as it may be. Nothing of it is run, and no picture or HTML is shown. Copy
lcmd_plugin.py (plugins/python) into the folder of the plugin."""

import json
import re

import lcmd_plugin

# A larger file is not read.
MAX_FILE = 32 * 1024 * 1024
# What the viewer gets; lcmd takes at most 4 MiB of Markdown.
MAX_SHOWN = 3 * 1024 * 1024
# Characters of one cell or output.
MAX_PART = 256 * 1024

# The colours of a terminal, and other control characters.
CONTROL = re.compile(r"\x1b\[[0-?]*[ -/]*[@-~]|[\x00-\x08\x0b-\x1f\x7f-\x9f]")
FENCE = re.compile(r"( {0,3})(`{3,}|~{3,})(.*)")
# Blocks of HTML that go on until their end, also over empty lines.
HTML = (
    (re.compile(r" {0,3}<(pre|script|style|textarea)\b", re.I), None),
    (re.compile(r" {0,3}<!--"), "-->"),
)

POLISH = {
    "This file is damaged or is not a Jupyter notebook.":
        "Plik jest uszkodzony albo nie jest notatnikiem Jupytera.",
    "This notebook has an older format than 4, which this plugin cannot read.":
        "Notatnik ma format starszy niż 4, którego ta wtyczka nie czyta.",
    "This notebook is too large to read.": "Notatnik jest za duży, aby go odczytać.",
    "Not shown: %s": "Nie pokazano: %s",
}


def joined(value):
    """A text of a notebook: a string, or a list of its lines."""
    if isinstance(value, list):
        value = "".join(line for line in value if isinstance(line, str))
    return value if isinstance(value, str) else ""


def member(found, key, kind):
    value = found.get(key) if isinstance(found, dict) else None
    return value if isinstance(value, kind) else kind()


def language_of(book):
    metadata = member(book, "metadata", dict)
    return (member(member(metadata, "language_info", dict), "name", str)
            or member(member(metadata, "kernelspec", dict), "language", str))


def block(text, language=""):
    """A code block that `text` cannot end: its fence is longer than any in it."""
    longest = max(map(len, re.findall("`+", text)), default=0)
    fence = "`" * max(3, longest + 1)
    return "%s%s\n%s\n%s" % (fence, language, text.rstrip("\n"), fence)


def closed(text):
    """Markdown of a text cell, with what it left open closed, so that the next
    cell does not end up inside."""
    fence = end = None
    for line in text.split("\n"):
        if end:
            if end.lower() in line.lower():
                end = None
        elif fence:
            found = FENCE.fullmatch(line)
            if found and found[2].startswith(fence[1]) and not found[3].strip():
                fence = None
        else:
            found = FENCE.fullmatch(line)
            if found and not (found[2][0] == "`" and "`" in found[3]):
                # The indent closes a fence inside a list too.
                fence = found[1], found[2]
                continue
            for opening, closing in HTML:
                found = opening.match(line)
                if found:
                    end = closing or "</%s>" % found[1]
                    if end.lower() in line.lower():
                        end = None
    text = text.rstrip("\n")
    if fence:
        return "%s\n%s%s" % (text, *fence)
    return "%s\n%s" % (text, end) if end else text


class Notebook(lcmd_plugin.ViewerPlugin, lcmd_plugin.MetadataPlugin):
    id = "org.example.notebook"  # as in plugin.toml
    version = "1.0"
    provides = ("viewer", "metadata")
    polish = False

    def start(self, hello):
        self.polish = re.split("[-_]", hello.get("language", ""))[0] == "pl"

    def say(self, message):
        return POLISH[message] if self.polish else message

    def error(self, message):
        return lcmd_plugin.Error("invalid_data", self.say(message))

    def load(self, file):
        """The notebook as a dict with a list of cells."""
        with file.open() as data:
            contents = data.read(MAX_FILE + 1)
        if len(contents) > MAX_FILE:
            raise self.error("This notebook is too large to read.")
        damaged = "This file is damaged or is not a Jupyter notebook."
        try:
            book = json.loads(contents.decode("utf-8-sig"))
        except (ValueError, RecursionError):  # also too deeply nested
            raise self.error(damaged) from None
        if isinstance(book, dict) and "worksheets" in book:
            raise self.error(
                "This notebook has an older format than 4, which this plugin cannot read.")
        cells = book.get("cells") if isinstance(book, dict) else None
        if not isinstance(cells, list) or not all(isinstance(cell, dict) for cell in cells):
            raise self.error(damaged)
        return book

    def outputs(self, cell):
        """(kind, text) of the outputs: "text" to show, "named" to only name."""
        for output in member(cell, "outputs", list):
            kind = member(output, "output_type", str)
            if kind == "stream":
                yield "text", joined(output.get("text"))
            elif kind == "error":
                yield "text", "\n".join(
                    line for line in member(output, "traceback", list) if isinstance(line, str))
            elif kind in ("execute_result", "display_data"):
                data = member(output, "data", dict)
                if "text/plain" in data and not any(key.startswith("image/") for key in data):
                    yield "text", joined(data["text/plain"])
                others = sorted(key for key in data if key != "text/plain")
                if others:
                    yield "named", ", ".join(others)[:200]

    def parts(self, book):
        """(Markdown, whether something was cut) of each cell and output."""
        # Only what a language is written with may follow a fence.
        language = re.sub(r"[^A-Za-z0-9+#.-]", "", language_of(book))[:30]
        if language != language_of(book):
            language = ""

        def clean(text):
            text = CONTROL.sub("", text.replace("\r\n", "\n").replace("\r", "\n"))
            return text[:MAX_PART], len(text) > MAX_PART

        for cell in book["cells"]:
            source, cut = clean(joined(cell.get("source")))
            kind = cell.get("cell_type")
            if source.strip():
                if kind == "markdown":
                    yield closed(source), cut
                elif kind in ("code", "raw"):
                    yield block(source, language if kind == "code" else ""), cut
            for kind, text in self.outputs(cell):
                text, cut = clean(text)
                if kind == "named":
                    # In a block of its own, the names cannot be read as Markdown.
                    name = re.sub(r"[^A-Za-z0-9+./, -]", "", text)
                    yield "*%s*" % (self.say("Not shown: %s") % name), cut
                elif text.strip():
                    yield block(text), cut

    def show(self, file):
        shown, size, more = [], 0, False
        for part, cut in self.parts(self.load(file)):
            data = (part + "\n").encode("utf-8", "replace")
            size += len(data) + 1
            if size > MAX_SHOWN:
                more = True
                break
            shown.append(data)
            more = more or cut
        return lcmd_plugin.markdown(b"\n".join(shown), more)

    def read(self, file, fields):
        book = self.load(file)
        cells = book["cells"]
        code = [cell for cell in cells if cell.get("cell_type") == "code"]
        return {
            "language": language_of(book) or None,
            "cells": len(cells),
            "code_cells": len(code),
            "outputs": any(member(cell, "outputs", list) for cell in code),
        }


if __name__ == "__main__":
    lcmd_plugin.serve(Notebook())
