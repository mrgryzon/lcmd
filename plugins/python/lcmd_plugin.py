"""Helper for lcmd plugins in Python: standard library only, Python 3.9 or newer.

Copy this file into the folder of your plugin, next to plugin.toml:

    import lcmd_plugin

    class Notes(lcmd_plugin.Plugin):
        id = "org.example.notes"      # as in plugin.toml
        version = "1.0"
        provides = []                 # the kinds of plugin.toml

        def call(self, request, method, params):
            if method == "notes.count":
                return {"count": 3}
            return super().call(request, method, params)

    lcmd_plugin.serve(Notes())

A plugin for archive types starts from ArchivePlugin instead:

    class Mail(lcmd_plugin.ArchivePlugin):
        id = "org.example.mail"
        version = "1.0"

        def list(self, archive, folder):
            message = email.message_from_binary_file(archive.open())
            for number, part in enumerate(message.walk()):
                data = part.get_payload(decode=True) or b""
                yield lcmd_plugin.member(part.get_filename("text"), number, len(data))

        def read(self, archive, member):
            message = email.message_from_binary_file(archive.open())
            yield list(message.walk())[int(member)].get_payload(decode=True)

A plugin for a file system starts from FileSystemPlugin:

    class Hello(lcmd_plugin.FileSystemPlugin):
        id = "org.example.hello"
        version = "1.0"

        def list(self, target):
            yield lcmd_plugin.entry("hello.txt", 5)

        def stat(self, target):
            if target.path != "/hello.txt":
                raise lcmd_plugin.Error("not_found", "no such file")
            return lcmd_plugin.entry("hello.txt", 5)

        def read(self, target, offset, length):
            yield b"Hello"

A plugin for the viewer starts from ViewerPlugin:

    class Sums(lcmd_plugin.ViewerPlugin):
        id = "org.example.sums"
        version = "1.0"

        def show(self, file):
            data = file.open().read(1 << 20)
            return lcmd_plugin.rows([("Bytes", len(data)), ("Sum", sum(data))])

A plugin for fields of files starts from MetadataPlugin:

    class Sizes(lcmd_plugin.MetadataPlugin):
        id = "org.example.sizes"
        version = "1.0"

        def read(self, file, fields):
            with file.open() as data:
                return {"first": data.readline(200).decode("utf-8", "replace")}

A plugin that adds commands starts from CommandPlugin:

    class Lines(lcmd_plugin.CommandPlugin):
        id = "org.example.lines"
        version = "1.0"

        def run(self, command):
            count = 0
            for item in command.items:
                with item.open() as file:
                    count += sum(1 for _ in file)
            return {"message": "%d lines" % count}

Forms and settings need lcmd 1.0.0-beta.3: request.features has "forms" then,
request.settings holds the values of [settings] of the manifest, request.form()
shows a form during a command, and request.password() takes field=, setting= and
of="folder". Without the feature these raise the error "unsupported" instead of
being sent, as an older lcmd would ignore them and give another password.

It does the frames, the handshake, credit, cancelling and the two test methods of
the protocol (docs/PLUGIN_PROTOCOL.md). print() is safe: standard output goes to
standard error, whose last lines lcmd shows when the plugin fails.

This file is part of lcmd (GPL-3.0-or-later).
"""

import base64
import io
import json
import os
import struct
import sys
import threading
import traceback
from collections import deque

__all__ = [
    "Archive",
    "ArchivePlugin",
    "Cancelled",
    "Command",
    "CommandPlugin",
    "Error",
    "FileSystemPlugin",
    "MetadataPlugin",
    "Item",
    "Plugin",
    "Request",
    "Subject",
    "Target",
    "ViewerPlugin",
    "entry",
    "markdown",
    "member",
    "picture",
    "rows",
    "safe_name",
    "serve",
    "table",
    "text",
]

PROTOCOL = 1
MAX_MESSAGE = 1024 * 1024
MAX_DATA = 256 * 1024
INITIAL_CREDIT = 1024 * 1024
CREDIT_STEP = 512 * 1024
FIRST_PLUGIN_ID = 0x80000000
MAX_ASKS = 16
# A list of members is sent when it is about this long, as JSON.
MEMBER_BATCH = 64 * 1024
# The same for the entries of a folder, which the user sees as they come.
ENTRY_BATCH = 32 * 1024
# The longest name of an entry, in bytes.
MAX_NAME = 1024
# The feature of the handshake for forms, settings and named passwords.
FORMS = "forms"

_HEADER = struct.Struct("<IBI")
_MESSAGE, _DATA, _END = 1, 2, 3


class Error(Exception):
    """An error for lcmd: `code` from the list in the specification and one
    sentence for the user. Also raised when lcmd answers with an error. `field`:
    the key of the field of the connection form that is at fault."""

    def __init__(self, code, message="", field=None):
        super().__init__(message or code)
        self.code = code
        self.message = message
        self.field = field


class Cancelled(Error):
    """The request is no longer needed: let it pass through."""

    def __init__(self):
        super().__init__("cancelled", "cancelled")


class Plugin:
    """Base class of a plugin."""

    id = ""
    version = ""
    provides = ()

    def start(self, hello):
        """Called once with the parameters of the handshake, such as
        hello["language"]."""

    def call(self, request, method, params):
        """Answers a request with something json can write, or raises. Runs on a
        thread for each request, so several at the same time."""
        raise Error("unknown_method", "unknown method")


def member(name, id=None, size=None, **more):
    """A member of an archive for ArchivePlugin.list: a file with an id and a size,
    or something else with folder=True, deferred=True or link="target". Other keys as
    in the specification; those that are None are left out. A name that is no
    Unicode may be bytes, or a str with surrogates as os.fsdecode makes them."""
    found = {}
    if isinstance(name, str):
        try:
            name.encode("utf-8")
        except UnicodeEncodeError:
            name = name.encode("utf-8", "surrogateescape")
    if isinstance(name, str):
        found["name"] = name
    else:
        found["name_base64"] = base64.b64encode(name).decode("ascii")
    if id is not None:
        found["id"] = str(id)
    if size is not None:
        found["size"] = size
    found.update((key, value) for key, value in more.items() if value is not None)
    return found


class Archive:
    """The archive a request is about."""

    def __init__(self, request, params):
        source = params["source"]
        self.request = request
        self.type = params["type"]
        self.source = source["id"]
        self.name = source["name"]
        self.size = source["size"]
        # Only for types with local_path = true.
        self.path = source.get("path")

    def open(self):
        """The archive as a binary file to read, also where it has no path."""
        if self.path is not None:
            return open(self.path, "rb")
        return io.BufferedReader(_SourceFile(self), MAX_DATA)

    def password(self):
        """The password of the archive. When it is wrong, raise wrong_password():
        lcmd then asks the user and sends the request again."""
        return self.request.password()

    @staticmethod
    def wrong_password():
        return Error("wrong_password", "wrong password")


class _SourceFile(io.RawIOBase):
    """A source of lcmd as a file."""

    def __init__(self, archive):
        super().__init__()
        self._archive = archive
        self._position = 0

    def readable(self):
        return True

    def seekable(self):
        return True

    def seek(self, offset, whence=io.SEEK_SET):
        start = {
            io.SEEK_SET: 0,
            io.SEEK_CUR: self._position,
            io.SEEK_END: self._archive.size,
        }[whence]
        if start + offset < 0:
            raise ValueError("a position before the start of the file")
        self._position = start + offset
        return self._position

    def tell(self):
        return self._position

    def readinto(self, buffer):
        archive = self._archive
        length = min(len(buffer), MAX_DATA)
        data = archive.request.read(archive.source, self._position, length)
        buffer[: len(data)] = data
        self._position += len(data)
        return len(data)


class ArchivePlugin(Plugin):
    """Base class of a plugin for archive types ("Archive types" in the
    specification). Only list() and either read() or extract() are needed."""

    provides = ("archive",)

    def check(self, archive, head, tail):
        """Whether the plugin can list the file, for types with check = true."""
        return True

    def list(self, archive, folder):
        """Yields the members, made with member(). `folder`: the id of a deferred
        folder, or None for the archive itself."""
        raise Error("unknown_method", "unknown method")

    def read(self, archive, member):
        """Yields the contents of the file with this id as bytes, in any number of
        pieces."""
        raise Error("unknown_method", "unknown method")

    def extract(self, archive, members):
        """For ordered types: yields pairs of an id and the contents, which is an
        iterable of bytes, in the order of the list. `members`: the ids wanted, or
        None for all. Pairs that are not wanted are skipped without a look at the
        contents. An Error raised by the contents is about that file only."""
        raise Error("unknown_method", "unknown method")

    def write(self, archive, changes):
        """Writes the file changes.output: `archive` with the changes, or with None a
        new archive. For types with `can` in the manifest. `changes`: see Changes.
        Never touches the archive itself."""
        raise Error("unknown_method", "unknown method")

    def call(self, request, method, params):
        if method == "archive.check":
            head, tail = (base64.b64decode(params[key]) for key in ("head", "tail"))
            return {"match": bool(self.check(Archive(request, params), head, tail))}
        if method == "archive.list":
            members = self.list(Archive(request, params), params.get("folder"))
            _send_list(request, "members", members, MEMBER_BATCH)
            return None
        if method == "archive.read":
            for data in self.read(Archive(request, params), params["member"]):
                request.send(data)
            return None
        if method == "archive.extract":
            wanted = params.get("members")
            _send_files(request, self.extract(Archive(request, params), wanted), wanted)
            return None
        if method == "archive.write":
            archive = Archive(request, params) if params.get("source") else None
            self.write(archive, Changes(request, params))
            return None
        return super().call(request, method, params)


class Changes:
    """The changes of an archive: iterate over it. Each is a dict with "change"
    ("delete", "rename" or "add") and the keys of the specification."""

    def __init__(self, request, params):
        self.request = request
        # The path of the file to write. It does not exist yet.
        self.output = params["output"]
        # One of `levels` in the manifest, or None.
        self.level = params.get("level")
        # Encrypt what is added, with password().
        self.encrypt = params.get("encrypt", False)
        # The number of changes, and the bytes of all files to add.
        self.count = params["changes"]
        self.size = params["size"]

    def __iter__(self):
        rest = b""
        while True:
            data = self.request.receive()
            if not data:
                break
            lines = (rest + data).split(b"\n")
            rest = lines.pop()
            for line in lines:
                yield json.loads(line.decode("utf-8"))
        if rest:
            raise Error("invalid_params", "half a change")

    def progress(self, done):
        """Says how many bytes of the files to add are stored: at least every few
        seconds."""
        self.request.progress(done, self.size)

    def password(self):
        """The password for what is added, and of the archive to change. Do not catch
        the error."""
        return self.request.password()


class Subject:
    """The file a MetadataPlugin or ViewerPlugin is asked about."""

    def __init__(self, request, params):
        source = params["source"]
        self.request = request
        # The id of the table in the manifest.
        self.provider = params["id"]
        self.source = source["id"]
        self.name = source["name"]
        self.size = source.get("size") or 0
        self.path = source.get("path")
        # Seconds since 1970, or None.
        self.modified = params.get("modified")
        self.folder = params.get("folder", False)

    def open(self):
        """The file as a binary file to read, also where it has no path."""
        if self.path is not None:
            return open(self.path, "rb")
        return io.BufferedReader(_SourceFile(self), MAX_DATA)


class MetadataPlugin(Plugin):
    """Base class of a plugin for fields of files ("Metadata" in the
    specification)."""

    provides = ("metadata",)

    def read(self, file, fields):
        """The values of the wanted fields of a Subject, as a dict by their ids.
        Leave out (or give None for) what the file has not."""
        raise Error("unknown_method", "unknown method")

    def call(self, request, method, params):
        if method == "metadata.read":
            found = self.read(Subject(request, params), params["fields"])
            return {"values": {k: v for k, v in found.items() if v is not None}}
        return super().call(request, method, params)


def picture(width, height, data, format="rgba", alpha=False, **more):
    """A picture for ViewerPlugin.picture: `data` is bytes, or an iterable of bytes.
    With format="rgba" four bytes for each pixel, row after row, with format="png" a
    PNG file of this size. Other keys as in the specification (oriented, orientation,
    stride)."""
    info = {"width": width, "height": height, "format": format, "alpha": alpha}
    info.update((key, value) for key, value in more.items() if value is not None)
    return info, data


def text(content, spans=(), more=False):
    """Plain text for ViewerPlugin.show: a str, bytes in UTF-8, or an iterable of
    them. `spans`: parts to colour, each [line, start, end, kind]. `more`: something
    of the file was left out."""
    return {"as": "text"}, content, list(spans), more


def markdown(content, more=False):
    """Markdown for ViewerPlugin.show, as for text()."""
    return {"as": "markdown"}, content, [], more


def rows(pairs, more=False):
    """Keys and values for ViewerPlugin.show."""
    return {"as": "rows"}, None, ([str(k), str(v)] for k, v in pairs), more


def table(columns, rows, more=False):
    """A table for ViewerPlugin.show: the names of the columns, and rows of cells."""
    first = {"as": "table", "columns": [str(name) for name in columns]}
    cells = (["" if cell is None else str(cell) for cell in row] for row in rows)
    return first, None, cells, more


class ViewerPlugin(Plugin):
    """Base class of a plugin for the viewer ("Viewers" in the specification)."""

    provides = ("viewer",)

    def picture(self, file, max_edge):
        """The picture of a Subject, made with picture(). `max_edge`: the longest
        edge that is needed, or None."""
        raise Error("unknown_method", "unknown method")

    def show(self, file):
        """Any other content of a Subject, made with text(), markdown(), rows() or
        table()."""
        raise Error("unknown_method", "unknown method")

    def call(self, request, method, params):
        if method == "viewer.picture":
            info, data = self.picture(Subject(request, params), params.get("max_edge"))
            request.partial(info)
            _send_data(request, data)
            return None
        if method == "viewer.show":
            first, content, items, more = self.show(Subject(request, params))
            request.partial(first)
            if content is None:
                _send_list(request, "rows", items, MEMBER_BATCH)
            else:
                _send_list(request, "spans", items, MEMBER_BATCH)
                _send_data(request, content)
            return {"more": True} if more else {}
        return super().call(request, method, params)


def _send_data(request, data):
    for piece in [data] if isinstance(data, (str, bytes, bytearray, memoryview)) else data:
        request.check_cancelled()
        if isinstance(piece, str):
            piece = piece.encode("utf-8", "replace")
        request.send(piece)


def _send_list(request, name, items, limit):
    batch, length = [], 0
    for found in items:
        request.check_cancelled()
        size = len(json.dumps(found, ensure_ascii=False).encode("utf-8", "replace"))
        if batch and length + size > limit:
            request.partial({name: batch})
            batch, length = [], 0
        batch.append(found)
        length += size
    if batch:
        request.partial({name: batch})


def _send_files(request, files, wanted):
    left = None if wanted is None else set(wanted)
    if left is not None and not left:
        return
    for number, contents in files:
        number = str(number)
        request.check_cancelled()
        if left is not None and number not in left:
            continue
        request.partial({"begin": number})
        try:
            for data in contents:
                request.send(data)
        except Cancelled:
            raise
        except Error as error:
            request.partial(
                {"failed": number, "code": error.code, "message": error.message}
            )
        else:
            request.partial({"done": number})
        if left is not None:
            left.discard(number)
            if not left:
                return


def entry(name, size=None, **more):
    """An entry of a folder for FileSystemPlugin.list and stat: a file with a size, or
    something else with folder=True or link="target". Other keys as in the
    specification; those that are None are left out."""
    found = {"name": name}
    if size is not None:
        found["size"] = size
    found.update((key, value) for key, value in more.items() if value is not None)
    return found


def safe_name(name):
    """`name` with everything replaced that lcmd does not take as the name of an entry,
    and control characters; always the same for the same name. For two entries with the
    same name add something yourself."""
    name = "".join(
        "_" if c == "/" or ord(c) < 32 or 127 <= ord(c) < 160 or 0xD800 <= ord(c) < 0xE000 else c
        for c in name
    )
    name = name.encode("utf-8")[:MAX_NAME].decode("utf-8", "ignore")
    if name in ("", ".", ".."):
        name = name.replace(".", "_") + "_"
    return name


class Target:
    """The file or folder a request is about."""

    def __init__(self, request, params):
        connection = params.get("connection") or {}
        self.request = request
        self.scheme = params["scheme"]
        # Empty when the file system has no fields.
        self.connection = connection.get("id", "")
        # By the keys of the form; fields left empty are missing.
        self.settings = connection.get("settings", {})
        # "/" for the root, otherwise "/" before each name; empty in connect().
        self.path = params.get("path", "")

    @property
    def names(self):
        """The path as a list of names."""
        return [name for name in self.path.split("/") if name]


class Input:
    """The contents of a file to store: iterate over it to the end. An exception while
    you do means that the rest does not come: store nothing then."""

    def __init__(self, request, params):
        # Not None: keep this many bytes of the file and write after them.
        self.offset = params.get("offset")
        # The file must not exist.
        self.new = params.get("new", False)
        # How much comes, or None.
        self.size = params.get("size")
        # A file with the contents, only with local_path = true.
        self.path = params.get("local_path")
        self.received = 0
        self._request = request

    def __iter__(self):
        if self.path is not None:
            with open(self.path, "rb") as file:
                while True:
                    data = file.read(MAX_DATA)
                    if not data:
                        return
                    self.received += len(data)
                    yield data
        while True:
            data = self._request.receive()
            if not data:
                return
            self.received += len(data)
            yield data


class Item:
    """A marked or focused file or folder of a command."""

    def __init__(self, request, data):
        self.request = request
        self.name = data["name"]
        self.folder = data.get("folder", False)
        # None for a folder, or when lcmd does not know it.
        self.size = data.get("size")
        self.modified = data.get("modified")
        # Only for a local file or folder.
        self.path = data.get("path")
        self.source = data.get("source")

    def open(self):
        """The file as a binary file to read, also where it has no path."""
        if self.path is not None:
            return open(self.path, "rb")
        if self.source is None:
            raise Error("unsupported", "this cannot be read")
        return io.BufferedReader(_SourceFile(self), MAX_DATA)


class Command:
    """A command that is run: `id` as in the manifest; `folder` and `other_folder`,
    dicts with "name" and, when lcmd can say, "path" or "place"; `items`, a list
    of Item; `language`; and `request` for progress(), password() and ask()."""

    def __init__(self, request, params):
        self.request = request
        self.id = params["command"]
        self.folder = params["folder"]
        self.other_folder = params["other_folder"]
        self.language = params["language"]
        self.items = [Item(request, item) for item in params["items"]]


class CommandPlugin(Plugin):
    """Base class of a plugin that adds commands ("Commands" in the
    specification)."""

    provides = ("command",)

    def run(self, command):
        """Runs a Command. Returns None, or a dict with any of "message" (a short
        sentence), "text" (a longer result), "refresh" (folders to read again),
        "open" (a folder to show) and "select" (names). command.items are the
        marked files (item.name, item.folder, item.open()). A folder is
        {"path": ...} or {"place": {"scheme": ..., "path": ...}}. Call
        command.request.progress() every few seconds while the work takes long."""
        raise Error("unknown_method", "unknown method")

    def call(self, request, method, params):
        if method == "command.run":
            return self.run(Command(request, params))
        return super().call(request, method, params)


class FileSystemPlugin(Plugin):
    """Base class of a plugin for file systems ("File systems" in the specification).
    Only list(), stat() and read() are needed; the rest is for what `can` in the
    manifest says. Raise an Error with a code such as "not_found", "already_exists" or
    "unavailable" (the server is gone)."""

    provides = ("filesystem",)

    def connect(self, target):
        """The only request in which the user can be asked (request.password,
        request.ask)."""

    def list(self, target):
        """Yields the entries, made with entry(). May return (not yield) a list of
        words when only that is possible in the folder."""
        raise Error("unknown_method", "unknown method")

    def stat(self, target):
        """One entry, never the root."""
        raise Error("unknown_method", "unknown method")

    def read(self, target, offset, length):
        """Yields the contents as bytes: from `offset` on (0 without `ranges`), at most
        `length` bytes unless that is None. Raise when the file cannot be read to its
        end: what was yielded counts as all of it otherwise."""
        raise Error("unknown_method", "unknown method")

    def write(self, target, data):
        """Stores a file. `data` is an Input."""
        raise Error("unsupported", "this is not possible here")

    def create_folder(self, target):
        raise Error("unsupported", "this is not possible here")

    def remove(self, target, folder):
        """Deletes a file or link, or with `folder` an empty folder (only asked with
        "remove_folder" in the manifest)."""
        raise Error("unsupported", "this is not possible here")

    def rename(self, target, to):
        """Renames within a folder, or moves to another one with `move`."""
        raise Error("unsupported", "this is not possible here")

    def copy(self, target, to):
        """Copies a file, replacing one at `to`."""
        raise Error("unsupported", "this is not possible here")

    def set(self, target, modified, mode):
        """Sets the time (seconds since 1970) and the mode, unless they are None."""
        raise Error("unsupported", "this is not possible here")

    def space(self, target):
        """The bytes that are free, or a pair with the total too."""
        raise Error("unsupported", "this is not possible here")

    def call(self, request, method, params):
        if not method.startswith("filesystem."):
            return super().call(request, method, params)
        name = method[len("filesystem."):]
        target = Target(request, params)
        if name == "connect":
            self.connect(target)
        elif name == "list":
            limit = []

            def entries():
                limit.append((yield from self.list(target)))

            _send_list(request, "entries", entries(), ENTRY_BATCH)
            if limit[0] is not None:
                return {"can": list(limit[0])}
        elif name == "stat":
            return self.stat(target)
        elif name == "read":
            return {"length": self._read(target, params)}
        elif name == "write":
            data = Input(request, params)
            self.write(target, data)
            return {"length": data.received}
        elif name == "create_folder":
            self.create_folder(target)
        elif name == "remove":
            self.remove(target, params.get("folder", False))
        elif name in ("rename", "copy"):
            getattr(self, name)(target, params["to"])
        elif name == "set":
            self.set(target, params.get("modified"), params.get("mode"))
        elif name == "space":
            space = self.space(target)
            if isinstance(space, tuple):
                return {"available": space[0], "total": space[1]}
            return {"available": space}
        else:
            raise Error("unknown_method", "unknown method")
        return None

    def _read(self, target, params):
        contents = self.read(target, params.get("offset", 0), params.get("length"))
        sent = 0
        if "local_path" in params:
            with open(params["local_path"], "xb") as file:
                for data in contents:
                    target.request.check_cancelled()
                    file.write(data)
                    sent += len(data)
            return sent
        for data in contents:
            target.request.send(data)
            sent += len(data)
        return sent


class _Stream:
    """Data that arrived for one stream."""

    def __init__(self):
        self.chunks = deque()
        self.open = INITIAL_CREDIT
        self.used = 0
        self.complete = False

    def receive(self, chunk):
        self.open -= len(chunk)
        if self.complete or self.open < 0:
            raise ValueError("unexpected data")
        self.chunks.append(chunk)

    def take(self):
        """The next chunk (or None) and the credit to give back."""
        if not self.chunks:
            return None, 0
        chunk = self.chunks.popleft()
        self.used += len(chunk)
        credit = 0
        if self.used >= CREDIT_STEP:
            credit, self.used = self.used, 0
            self.open += credit
        return chunk, credit


class _Ask:
    """A request of the plugin."""

    def __init__(self):
        self.data = _Stream()
        self.answer = None
        self.dropped = False


class Request:
    """A request of lcmd. Its methods raise Cancelled when lcmd no longer needs
    the answer."""

    def __init__(self, link, number):
        self._link = link
        self._id = number
        self._credit = INITIAL_CREDIT
        self._input = _Stream()
        self._cancelled = False
        self._wrote = False
        # The values of [settings] of the manifest, with their defaults; empty
        # when there are none, and in an lcmd without forms.
        self.settings = {}

    @property
    def features(self):
        """What lcmd offers beyond the protocol as it was first, such as "forms"."""
        return self._link.features

    def _need_forms(self):
        if FORMS not in self.features:
            raise Error("unsupported", "This needs lcmd 1.0.0-beta.3 or newer.")

    @property
    def cancelled(self):
        """Whether lcmd no longer needs the answer. Look at it in long loops."""
        return self._cancelled or self._link.closed

    def check_cancelled(self):
        if self.cancelled:
            raise Cancelled()

    def _wait(self, ready):
        """Waits (holding the lock) until ready() is true."""
        while True:
            self.check_cancelled()
            if ready():
                return
            self._link.news.wait()

    def _spend(self, least, wanted):
        with self._link.news:
            self._wait(lambda: self._credit >= least)
            size = min(self._credit, wanted)
            self._credit -= size
            return size

    def send(self, data):
        """Sends bytes of the output stream. The end is sent with the result."""
        view = memoryview(data).cast("B")
        while len(view):
            size = self._spend(1, min(len(view), MAX_DATA))
            self._wrote = True
            self._link.write(_DATA, self._id, view[:size])
            view = view[size:]

    def partial(self, result):
        """Sends a part of a long answer, at most 256 KiB as JSON."""
        payload = _encode({"type": "partial", "result": result})
        if len(payload) > MAX_DATA:
            raise Error("internal", "a partial result is too long")
        self._spend(len(payload), len(payload))
        self._link.write(_MESSAGE, self._id, payload)

    def progress(self, done=None, total=None, message=None):
        """Says how far the work is, and that it goes on: at least every few
        seconds while nothing else is sent."""
        self.check_cancelled()
        body = {"type": "progress"}
        for key, value in (("done", done), ("total", total), ("message", message)):
            if value is not None:
                body[key] = value
        self._link.send(self._id, body)

    def receive(self):
        """The next bytes of the input stream; b"" at its end."""
        return self._receive(self._id, self._input, lambda: self._input.complete)

    def _receive(self, number, stream, complete):
        with self._link.news:
            self._wait(lambda: stream.chunks or complete())
            chunk, credit = stream.take()
        if credit:
            self._link.send(number, {"type": "credit", "bytes": credit})
        return chunk or b""

    def password(self, prompt=None, wrong=False, key=None, field=None, setting=None, of=None):
        """Asks the user for a password; `wrong`: the last one was refused; `key`: which
        one, when a place needs several. Raises an Error with the code "cancelled" when
        they decline.

        With forms, at most one of these says which password: `field`, a "secret" field
        of the connection form; `setting`, one of [settings], which lcmd never asks for
        ("password_required" when nothing is saved); of="folder", in a command that of
        the folder it was started in (with `field` for another one of that
        connection)."""
        named = {"field": field, "setting": setting, "of": of}
        named = {name: value for name, value in named.items() if value is not None}
        if named:
            self._need_forms()
        params = {"wrong": bool(wrong), **named}
        if key is not None:
            params["key"] = key
        if prompt is not None:
            params["prompt"] = prompt
        return self._ask("password", params, [])["password"]

    def form(self, key, fields, text=None, ok=None, groups=None, values=None, errors=None):
        """Shows a form during a command and returns the values of its fields by their
        keys; an empty field is missing. `key` names the form: lcmd fills in the last
        answers, never passwords. `fields`: dicts as in the manifest. `values`: what
        fields hold instead of the last answers. `errors`: what is wrong with fields, by
        key, to show the form again. Raises an Error with the code "cancelled" when the
        user cancels: let it pass."""
        self._need_forms()
        params = {"key": key, "fields": fields}
        optional = (("text", text), ("ok", ok), ("groups", groups), ("values", values),
                    ("errors", errors))
        params.update((name, value) for name, value in optional if value is not None)
        return self._ask("form", params, [])["values"]

    def ask(self, key, title, text, choices):
        """Asks the user to choose; returns the id of a choice. For file systems and
        commands.
        `key` says what the answer depends on. `choices`: dicts with id, label and
        remember (optional). Raises an Error with the code "cancelled" when they
        decline."""
        params = {"key": key, "title": title, "text": text, "choices": choices}
        return self._ask("ask", params, [])["choice"]

    def read(self, source, offset, length):
        """Reads bytes of a source (its id); fewer only at the end of the file."""
        chunks = []
        self._ask("read", {"source": source, "offset": offset, "length": length}, chunks)
        return b"".join(chunks)

    def _ask(self, method, params, chunks):
        link = self._link
        ask = _Ask()
        with link.news:
            self._wait(lambda: len(link.asks) < MAX_ASKS)
            while True:
                number = FIRST_PLUGIN_ID | link.asked
                link.asked = (link.asked + 1) % FIRST_PLUGIN_ID
                if number not in link.asks:
                    break
            link.asks[number] = ask
        try:
            link.send(
                number,
                {"type": "request", "method": method, "params": params, "for": self._id},
            )
            while True:
                chunk = self._receive(
                    number, ask.data, lambda: ask.data.complete or ask.answer
                )
                if not chunk:
                    break
                chunks.append(chunk)
            with link.news:
                self._wait(lambda: ask.answer)
        finally:
            with link.news:
                if ask.answer:
                    link.asks.pop(number, None)
                    link.news.notify_all()
                else:
                    ask.dropped = True
            if not ask.answer:
                link.send(number, {"type": "cancel"})
        if ask.answer["type"] == "error":
            raise Error(ask.answer.get("code", "internal"), ask.answer.get("message", ""))
        return ask.answer.get("result")


def _encode(body):
    payload = json.dumps(body, ensure_ascii=False, separators=(",", ":"), allow_nan=False)
    # Names that are no Unicode (surrogates) must not break the frame.
    payload = payload.encode("utf-8", "replace")
    if len(payload) > MAX_MESSAGE:
        raise Error("internal", "a message is too long")
    return payload


class _Link:
    """The connection to lcmd."""

    def __init__(self, plugin, reader, writer):
        self.plugin = plugin
        self.reader = reader
        self.writer = writer
        self.writing = threading.Lock()
        self.news = threading.Condition()
        self.requests = {}
        self.asks = {}
        self.asked = 0
        self.closed = False
        self.features = ()

    def write(self, kind, number, payload):
        try:
            with self.writing:
                self.writer.write(_HEADER.pack(len(payload), kind, number))
                self.writer.write(payload)
                self.writer.flush()
        except (OSError, ValueError):
            # lcmd is gone; serve() ends when it sees the end of the input.
            raise Cancelled() from None

    def send(self, number, body):
        self.write(_MESSAGE, number, _encode(body))

    def read_frame(self):
        header = self.reader.read(_HEADER.size)
        if not header:
            return None
        if len(header) < _HEADER.size:
            raise ValueError("the input ended inside a frame")
        length, kind, number = _HEADER.unpack(header)
        if kind not in (_MESSAGE, _DATA, _END) or length > (
            MAX_MESSAGE if kind == _MESSAGE else MAX_DATA
        ):
            raise ValueError("not a frame")
        payload = self.reader.read(length) if length else b""
        if len(payload) < length:
            raise ValueError("the input ended inside a frame")
        return kind, number, payload

    def run(self):
        greeted = False
        while True:
            frame = self.read_frame()
            if frame is None:
                return
            kind, number, payload = frame
            body = json.loads(payload.decode("utf-8")) if kind == _MESSAGE else None
            if not greeted:
                greeted = self.greet(number, body)
            elif number >= FIRST_PLUGIN_ID:
                self.receive_answer(kind, number, payload, body)
            elif body is not None and body["type"] == "request":
                request = Request(self, number)
                with self.news:
                    self.requests[number] = request
                threading.Thread(
                    target=self.serve,
                    args=(request, body["method"], body.get("params")),
                    daemon=True,
                ).start()
            else:
                self.receive(kind, number, payload, body)

    def greet(self, number, body):
        if body is None or body.get("method") != "hello":
            raise ValueError("no handshake")
        hello = body["params"]
        if PROTOCOL not in hello["protocols"]:
            text = "only protocol %d is supported" % PROTOCOL
            self.send(
                number, {"type": "error", "code": "unsupported_version", "message": text}
            )
            return False
        self.features = tuple(hello.get("features", ()))
        self.plugin.start(hello)
        result = {
            "protocol": PROTOCOL,
            "id": self.plugin.id,
            "version": self.plugin.version,
            "provides": list(self.plugin.provides),
        }
        self.send(number, {"type": "result", "result": result})
        return True

    def receive_answer(self, kind, number, payload, body):
        with self.news:
            ask = self.asks.get(number)
            if ask is None:
                return
            if body is not None:
                if body["type"] in ("result", "error"):
                    ask.answer = body
                    if ask.dropped:
                        del self.asks[number]
            elif ask.dropped:
                pass
            elif kind == _DATA:
                ask.data.receive(payload)
            else:
                ask.data.complete = True
            self.news.notify_all()

    def receive(self, kind, number, payload, body):
        with self.news:
            request = self.requests.get(number)
            if request is None:
                # It crossed with the answer.
                return
            if kind == _DATA:
                request._input.receive(payload)
            elif kind == _END:
                request._input.complete = True
            elif body["type"] == "cancel":
                request._cancelled = True
            elif body["type"] == "credit":
                request._credit += body["bytes"]
            else:
                raise ValueError("a wrong message")
            self.news.notify_all()

    def serve(self, request, method, params):
        try:
            # lcmd adds the settings to every method with a dot.
            if "." in method and isinstance(params, dict):
                request.settings = params.get("settings") or {}
            if method == "echo":
                result = params
            elif method == "stream":
                result = _stream(request, params)
            else:
                result = self.plugin.call(request, method, params)
            payload = _encode({"type": "result", "result": result})
            if request._wrote:
                self.write(_END, request._id, b"")
        except Error as error:
            reply = {"type": "error", "code": error.code, "message": error.message}
            if error.field is not None:
                reply["field"] = error.field
            payload = _encode(reply)
        except Exception as error:  # pylint: disable=broad-except
            traceback.print_exc()
            text = "%s: %s" % (type(error).__name__, error)
            payload = _encode({"type": "error", "code": "internal", "message": text[:500]})
        with self.news:
            del self.requests[request._id]
        try:
            self.write(_MESSAGE, request._id, payload)
        except Cancelled:
            pass


def _stream(request, params):
    size = params["size"]
    pattern = bytes(range(251)) * 262
    sent = 0
    while sent < size:
        # Whole patterns, so that every chunk starts with byte 0.
        chunk = pattern[: size - sent]
        request.send(chunk)
        sent += len(chunk)
    return {"size": size}


def _take_streams():
    """Keeps standard input and output for the protocol, so that neither print()
    nor a program the plugin starts can get in between."""
    reader = os.dup(0)
    writer = os.dup(1)
    if os.name == "nt":
        import msvcrt

        msvcrt.setmode(reader, os.O_BINARY)
        msvcrt.setmode(writer, os.O_BINARY)
    null = os.open(os.devnull, os.O_RDONLY)
    os.dup2(null, 0)
    os.close(null)
    os.dup2(2, 1)
    for stream in (sys.stdout, sys.stderr):
        stream.reconfigure(encoding="utf-8", errors="backslashreplace", line_buffering=True)
    return os.fdopen(reader, "rb"), os.fdopen(writer, "wb")


def serve(plugin):
    """Serves `plugin` until lcmd closes the connection, then ends the process."""
    link = _Link(plugin, *_take_streams())
    status = 0
    try:
        link.run()
    except Cancelled:
        pass
    except Exception:  # pylint: disable=broad-except
        traceback.print_exc()
        status = 1
    with link.news:
        link.closed = True
        link.news.notify_all()
    sys.stderr.flush()
    # Not sys.exit(): it would wait for locks that threads still hold.
    os._exit(status)
