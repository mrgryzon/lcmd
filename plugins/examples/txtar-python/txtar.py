"""An example plugin for lcmd: txtar files open like folders, and can be made and changed.

A txtar file is a comment followed by files, each after a line "-- name --".
To try it, copy this folder to the plugin folder under the name
org.example.txtar, together with lcmd_plugin.py (plugins/python/).

This file is part of lcmd (GPL-3.0-or-later).
"""

import collections

import lcmd_plugin

# A file for a new archive: `size` bytes of `path` from `start` on. `id`: of one that
# was in the archive.
Part = collections.namedtuple("Part", "id name path start size")


def unsupported(message, *names):
    """What txtar files have no way to say."""
    return lcmd_plugin.Error("unsupported", message % names)


def file_name(line):
    """The name of the file that `line` starts, if it starts one."""
    text = line.rstrip(b"\r\n")
    if len(text) > 6 and text.startswith(b"-- ") and text.endswith(b" --"):
        return text[3:-3].strip()
    return None


def files(archive):
    """Yields (name, start, size) of each file, reading the archive once."""
    name, start, position = None, 0, 0
    for line in archive:
        found = file_name(line)
        if found is not None:
            if name is not None:
                yield name, start, position - start
            name, start = found, position + len(line)
        position += len(line)
    if name is not None:
        yield name, start, position - start


def data(part):
    with open(part.path, "rb") as file:
        file.seek(part.start)
        size = part.size
        while size > 0:
            piece = file.read(min(size, 65536))
            if not piece:
                raise lcmd_plugin.Error("invalid_data", "“%s” has changed." % part.name)
            size -= len(piece)
            yield piece


def ends_a_line(part):
    """Whether another file can follow: a marker is a line of its own."""
    if part.size == 0:
        return True
    with open(part.path, "rb") as file:
        file.seek(part.start + part.size - 1)
        return file.read(1) == b"\n"


def check(part):
    """Whether the archive can store `part`."""
    name = part.name.encode("utf-8", "surrogateescape")
    if b"\n" in name or b"\r" in name or file_name(b"-- %s --" % name) != name:
        raise unsupported("Text archives cannot store the name “%s”.", part.name)
    if part.id is None:
        with open(part.path, "rb") as file:
            if any(file_name(line) is not None for line in file):
                raise unsupported("“%s” has a line that would start another file.", part.name)


class Txtar(lcmd_plugin.ArchivePlugin):
    id = "org.example.txtar"
    version = "1.0"

    def list(self, archive, folder):
        with archive.open() as file:
            for name, start, size in files(file):
                # The id says where the file is: reading it needs no second look.
                # A name that is not UTF-8 keeps its bytes.
                name = name.decode("utf-8", "surrogateescape")
                yield lcmd_plugin.member(name, "%d:%d" % (start, size), size)

    def read(self, archive, member):
        start, size = (int(part) for part in member.split(":"))
        with archive.open() as file:
            file.seek(start)
            while size > 0:
                data = file.read(min(size, 65536))
                if not data:
                    raise lcmd_plugin.Error("invalid_data", "The archive has changed.")
                size -= len(data)
                yield data

    def write(self, archive, changes):
        parts, folders, comment = {}, [], b""
        if archive:
            with archive.open() as file:
                for name, start, size in files(file):
                    id, name = "%d:%d" % (start, size), name.decode("utf-8", "surrogateescape")
                    parts[id] = Part(id, name, archive.path, start, size)
                file.seek(0)
                for line in file:
                    if file_name(line) is not None:
                        break
                    comment += line
        for change in changes:
            if change["change"] == "delete":
                parts.pop(change.get("id"), None)
            elif change["change"] == "rename":
                if change.get("id") in parts:
                    parts[change["id"]] = parts[change["id"]]._replace(name=change["to"])
            elif change.get("folder"):
                folders.append(change["name"] + "/")
            else:
                parts.pop(change.get("id"), None)
                name = change["name"]
                parts["new", name] = Part(None, name, change["path"], 0, change["size"])
        # A folder is there when a file is in it.
        for folder in folders:
            if not any(part.name.startswith(folder) for part in parts.values()):
                raise unsupported("Text archives have no empty folders.")
        # A file without a line break at its end can only be the last one.
        parts = sorted(parts.values(), key=lambda part: not ends_a_line(part))
        if len(parts) > 1 and not ends_a_line(parts[-2]):
            raise unsupported(
                "Only one file can be without a line break at its end, not “%s” and “%s”.",
                parts[-2].name, parts[-1].name)
        if parts and comment and not comment.endswith(b"\n"):
            comment += b"\n"
        done = 0
        with open(changes.output, "xb") as output:
            output.write(comment)
            for part in parts:
                check(part)
                output.write(b"-- %s --\n" % part.name.encode("utf-8", "surrogateescape"))
                for piece in data(part):
                    output.write(piece)
                    if part.id is None:
                        done += len(piece)
                changes.progress(done)


if __name__ == "__main__":
    lcmd_plugin.serve(Txtar())
