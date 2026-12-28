"""Text out of mail, and file names made of it. Everything here comes from
strangers: nothing may be trusted to be well formed.

This file is part of lcmd (GPL-3.0-or-later).
"""

import base64
import binascii
import codecs
import email.header
import hashlib
import re
import unicodedata

# A name stays well below the 255 bytes file systems allow, so that endings added
# when copying still fit.
MAX_NAME = 200

# Characters that change the direction of text, which can disguise an ending.
_BIDI = set("\u061c\u200e\u200f\u202a\u202b\u202c\u202d\u202e\u2066\u2067\u2068\u2069")
# Codecs that are no character sets of mail, and slow on large input.
_REFUSED = {"idna", "punycode"}


def decode_bytes(data, charset):
    """`data` as text in the character set a message claims. None when the claim
    is of no use."""
    try:
        name = codecs.lookup(charset or "utf-8").name
        if name in _REFUSED:
            return None
        # ASCII is often claimed for UTF-8.
        return data.decode("utf-8" if name == "ascii" else name, "replace")
    except (LookupError, ValueError):
        return None


def raw_bytes(text):
    """The bytes of a header as the parser of `email` gives it: what was not
    ASCII is in surrogates."""
    try:
        return text.encode("ascii", "surrogateescape")
    except UnicodeError:
        return text.encode("utf-8", "replace")


def raw_text(value):
    """A header as `email` gives it, as text: bytes that are not ASCII are taken for
    UTF-8. Encoded words stay. A header with such bytes comes as a Header object,
    whose str() has lost them."""
    if isinstance(value, email.header.Header):
        data = b"".join(
            part if isinstance(part, bytes) else raw_bytes(part)
            for part, _ in email.header.decode_header(value)
        )
    else:
        data = raw_bytes(str(value or ""))
    return data.decode("utf-8", "replace")


def header_text(value):
    """A header as readable text on one line, with encoded words decoded."""
    text = raw_text(value)
    try:
        parts = email.header.decode_header(text)
        text = "".join(
            part
            if isinstance(part, str)
            else decode_bytes(part, charset or "raw-unicode-escape")
            or part.decode("utf-8", "replace")
            for part, charset in parts
        )
    except Exception:  # pylint: disable=broad-except
        pass  # Broken encoded words are shown as they are.
    return " ".join(text.split())


def cut(text, limit):
    """`text` shortened to `limit` bytes of UTF-8, not inside a character."""
    return text.encode("utf-8", "replace")[:limit].decode("utf-8", "ignore")


def clean(text):
    """`text` without what a file name cannot have, or should not (also on
    Windows and FAT, where the file may be copied to)."""
    text = "".join(
        " " if c.isspace() else "_" if c in '/\\:*?"<>|' else c
        for c in text
        if c not in _BIDI and (c.isspace() or unicodedata.category(c) not in ("Cc", "Cs"))
    )
    return " ".join(text.split())


def file_name(text, fallback):
    """A safe name for an attachment: the last part of a path, shortened before
    its ending."""
    text = clean(re.split(r"[/\\]", text)[-1]).rstrip(" .")
    if not text.strip("."):
        return fallback
    stem, dot, ending = text.rpartition(".")
    if not stem or len(ending.encode("utf-8")) > 20:
        stem, dot, ending = text, "", ""
    ending = dot + ending
    return cut(stem, MAX_NAME - len(ending.encode("utf-8"))).rstrip() + ending


def numbered(name, taken):
    """`name`, or "name (2).ending" and so on when `taken` has it. Adds it."""
    stem, dot, ending = name.rpartition(".")
    if not stem:
        stem, dot, ending = name, "", ""
    found, number = name, 1
    while found.lower() in taken:
        number += 1
        found = "%s (%d)%s%s" % (stem, number, dot, ending)
    taken.add(found.lower())
    return found


def message_name(date, sender, subject, digest):
    """The file name of a message, without its ending:
    "<date> <sender> - <subject> [digest]". The digest (see message_digest)
    makes it unique; room is left for " (2)", " (deleted)" and ".eml"."""
    tail = " [%s]" % digest
    head = "%s %s - %s" % (date, cut(clean(sender), 60), clean(subject) or "(no subject)")
    return cut(head, MAX_NAME - len(tail) - len(" (999999) (deleted).eml")).rstrip() + tail


def numbered_message(base, number):
    """The name of the message `base`; the second of two equal ones gets " (2)"."""
    return "%s.eml" % base if number == 1 else "%s (%d).eml" % (base, number)


def message_digest(message_id, date, size, header):
    """A short hash of what a copy of a message keeps, so that it has the same name
    in every mailbox: Message-ID, Date and size, or without a Message-ID the whole
    header and the size."""
    known = "%s\0%s" % (" ".join(message_id.split()), " ".join(date.split()))
    data = known.encode("utf-8", "replace") if message_id.strip() else header.rstrip()
    return hashlib.sha256(data + b"\0%d" % size).hexdigest()[:10]


def decode_utf7(name):
    """A mailbox name from IMAP's modified UTF-7 (RFC 3501, 5.1.3). What is not
    valid stays as it is."""

    def shifted(found):
        text = found.group(1)
        if not text:
            return "&"
        try:
            data = base64.b64decode(text.replace(",", "/") + "=" * (-len(text) % 4), validate=True)
            return data.decode("utf-16-be")
        except (binascii.Error, ValueError):
            return found.group(0)

    return re.sub(r"&([^-]*)-", shifted, name)


def encode_utf7(text):
    """The opposite of decode_utf7."""

    def shifted(found):
        data = base64.b64encode(found.group(0).encode("utf-16-be", "surrogatepass"))
        return "&%s-" % data.decode("ascii").rstrip("=").replace("/", ",")

    return re.sub(r"[^\x20-\x7e]+", shifted, text.replace("&", "&-"))


def folder_text(name):
    """The opposite of folder_name. A name folder_name would not give (typed by
    the user) means what it says."""
    text = "" if name == "%00" else re.sub(
        r"%([0-9A-F]{2})", lambda found: chr(int(found.group(1), 16)), name
    )
    return text if folder_name(text) == name else name


def folder_name(text):
    """A mailbox name as the name of a folder. Reversible ("%XX"), so two
    mailboxes never get the same: "/", control characters, "%" itself, the names
    "." and "..", and an ending ".eml", which only messages have."""
    text = "".join(
        "%%%02X" % ord(c) if c in "%/" or ord(c) < 32 or ord(c) == 127 else c for c in text
    )
    if text in (".", ".."):
        return text.replace(".", "%2E")
    if text.lower().endswith(".eml"):
        return text[:-4] + "%2E" + text[-3:]
    return text or "%00"
