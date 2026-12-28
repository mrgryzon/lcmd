"""Fields of text files for lcmd: lines, words, characters, encoding and line
ends. Copy lcmd_plugin.py (plugins/python) into the folder of the plugin."""

import codecs

import lcmd_plugin

CHUNK = 64 * 1024
# A larger file has no fields.
LIMIT = 64 * 1024 * 1024
BOMS = (
    (codecs.BOM_UTF8, "utf-8-sig", "UTF-8 with BOM"),
    (codecs.BOM_UTF16_LE, "utf-16", "UTF-16"),
    (codecs.BOM_UTF16_BE, "utf-16", "UTF-16"),
)


def count(data, encoding, request):
    """Lines, words, characters and whether there is a CR LF; UnicodeError
    when the file is not in `encoding`."""
    decoder = codecs.getincrementaldecoder(encoding)()
    lines = words = characters = 0
    crlf = in_word = False
    last = ""
    while True:
        request.check_cancelled()
        chunk = data.read(CHUNK)
        text = decoder.decode(chunk, not chunk)
        if text:
            characters += len(text)
            lines += text.count("\n")
            crlf = crlf or "\r\n" in last + text
            found = len(text.split())
            # A word that goes on from the chunk before counts once.
            if found and in_word and not text[0].isspace():
                found -= 1
            words += found
            in_word = not text[-1].isspace()
            last = text[-1]
        if not chunk:
            break
    # The last line may lack its end.
    if last and last != "\n":
        lines += 1
    return lines, words, characters, crlf


class Text(lcmd_plugin.MetadataPlugin):
    id = "org.example.text"
    version = "1.0"

    def read(self, file, fields):
        if file.size > LIMIT:
            return {}
        with file.open() as data:
            start = data.read(4096)
            found = next((bom for bom in BOMS if start.startswith(bom[0])), None)
            if found:
                tries = [found[1:]]
            elif b"\0" in start:
                return {}  # Not text.
            else:
                tries = [("utf-8", "UTF-8"), ("latin-1", "8-bit")]
            for encoding, name in tries:
                data.seek(0)
                try:
                    lines, words, characters, crlf = count(data, encoding, file.request)
                except UnicodeError:
                    continue
                if name == "UTF-8" and characters == file.size:
                    name = "ASCII"
                return {
                    "lines": lines,
                    "words": words,
                    "characters": characters,
                    "encoding": name,
                    "crlf": crlf,
                }
        return {}


lcmd_plugin.serve(Text())
