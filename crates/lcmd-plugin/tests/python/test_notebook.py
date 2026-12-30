"""Unit tests of the sample "Jupyter notebooks" (plugins/examples/notebook-python).
The test `tests/examples.rs` copies the plugin next to this file and runs it."""

import io
import json
import unittest

import lcmd_plugin

import notebook


class File:
    """A file as the plugin gets it, with its contents."""

    def __init__(self, data):
        if not isinstance(data, bytes):
            data = json.dumps(data).encode()
        self.data = data
        self.size = len(data)

    def open(self):
        return io.BytesIO(self.data)


def made(*cells, **metadata):
    return {"nbformat": 4, "nbformat_minor": 5, "metadata": metadata, "cells": list(cells)}


def cell(kind, source, *outputs):
    found = {"cell_type": kind, "source": source, "metadata": {}}
    if kind == "code":
        found["outputs"] = list(outputs)
    return found


PYTHON = {"language_info": {"name": "python"}}


class Shown(unittest.TestCase):
    def setUp(self):
        self.plugin = notebook.Notebook()
        self.plugin.start({"language": "en"})

    def shown(self, data):
        first, content, _, more = self.plugin.show(File(data))
        self.assertEqual(first, {"as": "markdown"})
        return content.decode("utf-8"), more

    def fails(self, data):
        for ask in (self.plugin.show, lambda file: self.plugin.read(file, ["cells"])):
            with self.assertRaises(lcmd_plugin.Error) as raised:
                ask(File(data))
            self.assertEqual(raised.exception.code, "invalid_data")
        return raised.exception.message

    def test_cells_and_outputs(self):
        text, more = self.shown(made(
            cell("markdown", ["# Title\n", "Some text."]),
            cell("code", "print(1)",
                 {"output_type": "stream", "name": "stdout", "text": ["1\r\n"]},
                 {"output_type": "execute_result", "data": {"text/plain": "2"}},
                 {"output_type": "display_data",
                  "data": {"image/png": "AAAA", "text/html": "<b>x</b>"}},
                 {"output_type": "error", "ename": "E", "evalue": "v",
                  "traceback": ["\u001b[0;31mE\u001b[0m: v"]}),
            cell("raw", "as it is"),
            **PYTHON))
        self.assertFalse(more)
        self.assertEqual(text, "\n\n".join([
            "# Title\nSome text.",
            "```python\nprint(1)\n```",
            "```\n1\n```",
            "```\n2\n```",
            "*Not shown: image/png, text/html*",
            "```\nE: v\n```",
            "```\nas it is\n```",
        ]) + "\n")

    def test_code_cannot_leave_its_block(self):
        source = "x = '''\n````\n'''\n~~~"
        output = {"output_type": "stream", "text": "```\n# not a heading"}
        text, _ = self.shown(made(cell("code", source, output),
                                  language_info={"name": "py`\nthon <b>"}))
        self.assertEqual(text, "`````\n%s\n`````\n\n````\n```\n# not a heading\n````\n" % source)

    def test_text_cells_that_leave_something_open(self):
        for source, end in (("```python\nx", "```"), ("~~~~\n```", "~~~~"),
                            ("- a\n\n  ```\n  x", "  ```"), ("<!-- note", "-->"),
                            ("<pre>\n", "</pre>")):
            text, _ = self.shown(made(cell("markdown", source), cell("markdown", "Next")))
            self.assertEqual(text, "%s\n%s\n\nNext\n" % (source.rstrip("\n"), end), source)
        for source in ("```\nx\n```", "a ``` b", "``` a`b\ntext", "<!-- a -->", "    ```"):
            text, _ = self.shown(made(cell("markdown", source)))
            self.assertEqual(text, source + "\n", source)

    def test_large_notebooks_are_cut(self):
        text, more = self.shown(made(cell("code", "x" * (notebook.MAX_PART + 1))))
        self.assertTrue(more)
        self.assertLess(len(text), notebook.MAX_PART + 100)
        many = [cell("markdown", "y" * 100_000) for _ in range(100)]
        text, more = self.shown(made(*many))
        self.assertTrue(more)
        self.assertLessEqual(len(text.encode()), notebook.MAX_SHOWN)
        with self.assertRaises(lcmd_plugin.Error):
            self.plugin.show(File(b" " * (notebook.MAX_FILE + 1)))

    def test_broken_files(self):
        for data in (b"", b"{", b"\xff\xfe\x00", b"[]", b"null", {"cells": 3},
                     {"nbformat": 4}, {"nbformat": 4, "cells": [1]},
                     b"[" * 100_000, b'{"cells":' * 100_000):
            self.fails(data)
        self.assertIn("older format", self.fails({"nbformat": 3, "worksheets": []}))

    def test_odd_values_are_left_out(self):
        odd = {"nbformat": 4, "metadata": 5, "cells": [
            {"cell_type": 7, "source": {"a": 1}},
            {"cell_type": "code", "source": [1, None, "ok\ud800"], "outputs": 3},
            {"cell_type": "code", "source": "", "outputs": [
                None, {"output_type": "error", "traceback": "no"},
                {"output_type": "display_data", "data": []}]},
        ]}
        text, _ = self.shown(odd)
        self.assertEqual(text, "```\nok?\n```\n")
        self.assertEqual(self.shown(made())[0], "")

    def test_fields(self):
        data = made(cell("markdown", "a"), cell("code", "1"),
                    cell("code", "2", {"output_type": "stream", "text": "2"}), **PYTHON)
        fields = ["language", "cells", "code_cells", "outputs"]
        self.assertEqual(self.plugin.read(File(data), fields),
                         {"language": "python", "cells": 3, "code_cells": 2, "outputs": True})
        data = made(kernelspec={"language": "julia"})
        self.assertEqual(self.plugin.read(File(data), fields),
                         {"language": "julia", "cells": 0, "code_cells": 0, "outputs": False})

    def test_polish(self):
        self.plugin.start({"language": "pl_PL"})
        text, _ = self.shown(made(cell("code", "", {
            "output_type": "display_data", "data": {"image/png": ""}})))
        self.assertEqual(text, "*Nie pokazano: image/png*\n")
        self.assertIn("uszkodzony", self.fails(b"{"))


if __name__ == "__main__":
    unittest.main()
