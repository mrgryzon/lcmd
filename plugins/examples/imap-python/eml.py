"""The archive type "eml": one e-mail message as a folder of its parts.

The parts become files: the texts as message.txt and message.html, attachments
under their names, attached messages as .eml files (which open again), and the
headers as headers.txt. Nothing is rendered, run or fetched.

A message is made by a stranger, so names are made safe and depth, number of
parts and sizes are limited.

This file is part of lcmd (GPL-3.0-or-later).
"""

import base64
import binascii
import email
import email.policy
import email.utils
import hashlib
import mimetypes
import re
import threading

import lcmd_plugin

import names

MAX_MESSAGE = 100 * 1024 * 1024
MAX_DECODED = 256 * 1024 * 1024
MAX_DEPTH = 20
MAX_PARTS = 1000
# More than this and the parts are not looked for: the parser of Python takes
# very long for deeply nested messages.
MAX_NESTED = 500


def transfer_decoded(part):
    """The contents of a part, out of base64 and the like; what can be read of
    them when the encoding is broken."""
    if str(part.get("Content-Transfer-Encoding", "")).strip().lower() == "base64":
        data = re.sub(rb"[^A-Za-z0-9+/=]", b"", names.raw_bytes(part.get_payload()))
        try:
            return base64.b64decode(data, validate=True)
        except binascii.Error:
            data = data.replace(b"=", b"")
            data = data[: len(data) - (len(data) % 4 == 1)]
            return base64.b64decode(data + b"=" * (-len(data) % 4))
    return part.get_payload(decode=True) or b""


def as_text(part):
    """A text part as UTF-8."""
    data = transfer_decoded(part)
    charset = part.get_content_charset()
    text = names.decode_bytes(data, charset)
    if text is None:
        return data  # An unknown character set: the bytes as they are.
    result = text.encode("utf-8", "replace")
    # An HTML file may name its old character set itself: the mark at the start
    # says that it is UTF-8 now.
    converted = (charset or "").lower() not in ("", "utf-8", "us-ascii")
    if converted and part.get_content_type() == "text/html":
        result = b"\xef\xbb\xbf" + result
    return result


def attached_message(part):
    """A message/* part as the bytes of a message."""
    inner = part.get_payload()
    if not isinstance(inner, list):
        return transfer_decoded(part)
    encoding = str(part.get("Content-Transfer-Encoding", "")).strip().lower()
    if encoding in ("base64", "quoted-printable") and inner and not inner[0].keys():
        # Not allowed, but some programs encode attached messages.
        inner[0]["Content-Transfer-Encoding"] = encoding
        return transfer_decoded(inner[0])
    return b"\n".join(message.as_bytes() for message in inner)


def part_file(part):
    """(name, contents) of a part that is not made of parts."""
    content_type = part.get_content_type()
    try:
        given = names.header_text(part.get_filename(""))
    except Exception:  # pylint: disable=broad-except
        given = ""  # A name too broken to be read.
    if part.get_content_maintype() == "message":
        data = attached_message(part)
        if content_type == "message/rfc822":
            subject = email.message_from_bytes(data[:16384]).get("Subject")
            name = names.file_name(given or names.header_text(subject), "attached message")
            return name if name.lower().endswith(".eml") else name + ".eml", data
        return names.file_name(given, "report.txt"), data
    inline = not given and part.get_content_disposition() != "attachment"
    fixed = {"text/plain": "message.txt", "text/html": "message.html"}.get(content_type)
    if content_type.startswith("text/"):
        data = as_text(part) if fixed else transfer_decoded(part)
    else:
        data = transfer_decoded(part)
    if inline and fixed:
        return fixed, data
    ending = mimetypes.guess_extension(content_type) or ".bin"
    return names.file_name(given, fixed or "part" + ending), data


def headers_text(message):
    lines = ["%s: %s\n" % (key, names.header_text(value)) for key, value in message.raw_items()]
    return "".join(lines).encode("utf-8", "replace")


def parts_of(data):
    """(modified, [(name, contents)]) of the message in `data`."""
    lower = data.lower()
    nested = lower.count(b"multipart/") + lower.count(b"message/")
    try:
        if nested > MAX_NESTED:
            raise RecursionError
        # compat32 is the parser's lenient mode: it keeps what it cannot read.
        message = email.message_from_bytes(data, policy=email.policy.compat32)
    except RecursionError:
        note = b"This message is nested too deeply to be opened.\n"
        return None, [("omitted.txt", note)]
    try:
        modified = email.utils.parsedate_to_datetime(str(message["Date"])).timestamp()
    except Exception:  # pylint: disable=broad-except
        modified = None

    files = [("headers.txt", headers_text(message))]
    taken = {"headers.txt", "omitted.txt"}
    total, omitted = 0, 0
    # The parts, depth first, without recursion.
    waiting = [(message, 0)]
    while waiting:
        part, depth = waiting.pop()
        # get_payload() only where there are parts: up to Python 3.12 it fails for a
        # text that is not of the character set it names.
        if part.get_content_maintype() == "multipart" and part.is_multipart():
            if depth < MAX_DEPTH:
                waiting.extend((child, depth + 1) for child in reversed(part.get_payload()))
            else:
                omitted += 1
            continue
        if len(files) >= MAX_PARTS:
            omitted += 1
            continue
        try:
            name, contents = part_file(part)
        except Exception:  # pylint: disable=broad-except
            omitted += 1  # One broken part does not hide the others.
            continue
        if total + len(contents) > MAX_DECODED:
            omitted += 1
            continue
        total += len(contents)
        files.append((names.numbered(name, taken), contents))
    if omitted:
        note = "%d parts are not shown: too deep, too many, too large or damaged.\n" % omitted
        files.append(("omitted.txt", note.encode()))
    return modified, files


class Messages(lcmd_plugin.ArchivePlugin):
    id = "org.example.imap"
    version = "1.0"

    def __init__(self):
        # The last message parsed, for the many reads of an unpacking.
        self.last = (None, None)
        self.guard = threading.Lock()

    def parts(self, archive):
        if archive.size > MAX_MESSAGE:
            raise lcmd_plugin.Error("io", "The message is too large to be opened.")
        # Works for local files and for messages still on a server alike.
        with archive.open() as file:
            data = file.read(MAX_MESSAGE + 1)[:MAX_MESSAGE]
        key = hashlib.sha256(data).digest()
        with self.guard:
            if self.last[0] != key:
                self.last = (key, parts_of(data))
            return self.last[1]

    def list(self, archive, folder):
        modified, files = self.parts(archive)
        for number, (name, contents) in enumerate(files):
            yield lcmd_plugin.member(name, number, len(contents), modified=modified)

    def read(self, archive, member):
        files = self.parts(archive)[1]
        try:
            contents = files[int(member)][1]
        except (ValueError, IndexError):
            raise lcmd_plugin.Error("invalid_data", "The message has changed.") from None
        yield contents
