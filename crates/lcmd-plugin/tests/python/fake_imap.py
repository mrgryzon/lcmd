"""A scripted IMAP server for the tests of the IMAP sample plugin: just the commands
the plugin sends, over a few fixed mailboxes. Everything it was asked is kept.

Run as a program it serves on a port of its own (printed) until its input ends.
"""

import argparse
import base64
import re
import socket
import socketserver
import ssl
import sys
import threading
import time

USER, PASSWORD = "ann@example.org", 'corr "ect" \\ horse ź'
DATE = "05-Jan-2026 11:30:00 +0100"
# Commands that would remove messages for good: the plugin must never send them.
FORBIDDEN = (b"CLOSE", b"EXPUNGE", b"DELETE")
ATTACHMENT = bytes(range(256)) * 2000


def message(sender, subject, body="Hello\n"):
    return (
        "From: %s\nSubject: %s\nDate: Mon, 05 Jan 2026 10:00:00 +0000\n"
        "Content-Type: text/plain; charset=utf-8\nContent-Transfer-Encoding: 8bit\n\n%s"
        % (sender, subject, body)
    ).encode("utf-8").replace(b"\n", b"\r\n")


def with_attachment():
    encoded = base64.encodebytes(ATTACHMENT).decode()
    return (
        "From: =?utf-8?q?J=C3=B3zef?= <j@example.org>\nSubject: Files/and: more\n"
        'Content-Type: multipart/mixed; boundary="b"\n\n'
        "--b\nContent-Type: text/plain\n\nSee the file.\n"
        "--b\nContent-Type: application/octet-stream\n"
        "Content-Transfer-Encoding: base64\n"
        'Content-Disposition: attachment; filename="../../data.bin"\n\n%s--b--\n' % encoded
    ).encode().replace(b"\n", b"\r\n")


class Box:
    """A mailbox: its messages are lists [uid, bytes, flags, internal date]."""

    def __init__(self, attributes="", messages=()):
        self.attributes = attributes
        self.messages = [[uid, data, set(), DATE] for uid, data in messages]
        self.validity = 7
        self.next = max((m[0] for m in self.messages), default=0) + 1
        self.read_only = False
        self.rights = "lrswipkxtea"
        self.permanent = "\\Answered \\Flagged \\Draft \\Seen \\Deleted"


def odd_message():
    """What a copy must not touch: 8-bit text, a very long line, bare line feeds
    and an attachment of several megabytes."""
    encoded = base64.encodebytes(ATTACHMENT * 8).replace(b"\n", b"\r\n")
    return (
        b"Subject: odd\r\nDate: Tue, 06 Jan 2026 10:00:00 +0000\r\nMessage-ID: <odd@x>\r\n"
        b'Content-Type: multipart/mixed; boundary="b"\r\n\r\n'
        b"--b\r\n\r\n\xff\xfe\x80 8 bits\r\nbare\nline feeds\n\r\n" + b"long " * 40000 + b"\r\n"
        b"--b\r\nContent-Transfer-Encoding: base64\r\n\r\n" + encoded + b"--b--\r\n"
    )


def mailboxes():
    """{name: Box}, the names as the server has them."""
    return {
        b"INBOX": Box("", [(3, message("Ann <a@example.org>", "First")), (7, with_attachment())]),
        b"INBOX/Entw&APw-rfe": Box("", [(1, message("b@example.org", "Draft"))]),
        b"Lists": Box("\\Noselect"),
        b"Lists/50% off.eml": Box(),
        b"Big": Box("", [(n * 2, message("x@example.org", "Number %d" % n)) for n in range(1, 1001)]),
    }


# Folders in which things go wrong, for the tests of adding and deleting.
def faults():
    boxes = {name: Box() for name in (b"Full", b"Stored-then-lost", b"Lost", b"Slow")}
    boxes[b"ReadOnly"] = Box("", [(1, message("r@example.org", "Stays"))])
    boxes[b"ReadOnly"].read_only = True
    boxes[b"Kept"] = Box("", [(1, message("k@example.org", "Stays"))])
    boxes[b"Kept"].permanent = "\\Seen"
    boxes[b"Odd"] = Box("", [(1, odd_message())])
    return boxes


def unquoted(text):
    return re.sub(rb"\\(.)", rb"\1", text[1:-1]) if text.startswith(b'"') else text


class Handler(socketserver.StreamRequestHandler):
    def send(self, *lines):
        for line in lines:
            self.wfile.write((line.encode() if isinstance(line, str) else line) + b"\r\n")
        self.wfile.flush()

    def read_command(self):
        line = part = self.rfile.readline()
        # Only what a part of the command ends with is a literal, never what is in one.
        while found := re.search(rb"\{(\d+)\}\r\n\Z", part):
            if line.split()[1].upper() == b"APPEND":
                return line.rstrip(b"\r\n")  # The literal is read by append().
            self.send("+ go on")
            literal = self.rfile.read(int(found.group(1)))
            self.server.literals.append(literal)
            line = line[: line.rindex(found.group(0))] + literal
            part = self.rfile.readline()
            line += part
        return line.rstrip(b"\r\n")

    def secure(self):
        self.request = self.server.tls.wrap_socket(self.request, server_side=True)
        self.rfile = self.request.makefile("rb")
        self.wfile = self.request.makefile("wb")

    def handle(self):
        server = self.server
        try:
            if server.tls and not server.starttls:
                self.secure()
            self.send("* OK ready")
            self.box, self.writable = None, False
            while line := self.read_command():
                server.record(line)
                tag, _, rest = line.partition(b" ")
                self.command(tag.decode(), rest)
        except (OSError, ssl.SSLError, ValueError):
            pass  # The client went away.

    def command(self, tag, rest):
        server = self.server
        name, _, arguments = rest.partition(b" ")
        name = name.upper()
        done = tag + " OK done"
        words = rest.upper().split()
        if name in FORBIDDEN or words[:2] == [b"UID", b"EXPUNGE"]:
            server.forbidden.append(rest)
            self.send(tag + " BAD never")
            return
        if name == b"CAPABILITY":
            words = ["* CAPABILITY IMAP4rev1"]
            if server.starttls:
                words.append("STARTTLS")
            if server.plain:
                words.append("AUTH=PLAIN")
            words += ["UNSELECT", "ACL"] if server.unselect else []
            self.send(" ".join(words), done)
        elif name == b"STARTTLS" and server.starttls:
            self.send(done)
            self.secure()
        elif name == b"AUTHENTICATE":
            self.send("+ ")
            answer = base64.b64decode(self.rfile.readline()).decode()
            ok = answer == "\0%s\0%s" % (USER, server.password)
            self.send(done if ok else tag + " NO wrong")
        elif name == b"LOGIN":
            words = [
                re.sub(rb"\\(.)", rb"\1", word).decode()
                for word in re.findall(rb'"((?:\\.|[^"\\])*)"', arguments)
            ]
            ok = words == [USER, server.password]
            self.send(done if ok else tag + " NO wrong")
        elif name == b"LIST":
            for box, found in list(server.mailboxes.items()):
                self.send(b'* LIST (%s) "/" "%s"' % (found.attributes.encode(), box))
            self.send(done)
        elif name in (b"EXAMINE", b"SELECT"):
            self.box = server.mailboxes[unquoted(arguments)]
            self.writable = name == b"SELECT" and not self.box.read_only
            self.send(
                "* %d EXISTS" % len(self.box.messages),
                "* OK [UIDVALIDITY %d] valid" % self.box.validity,
                "* OK [PERMANENTFLAGS (%s)] flags" % self.box.permanent,
                tag + " OK [%s] done" % ("READ-WRITE" if self.writable else "READ-ONLY"),
            )
        elif name == b"UNSELECT":
            self.box = None
            self.send(done)
        elif name == b"MYRIGHTS":
            found = self.server.mailboxes[unquoted(arguments)]
            self.send("* MYRIGHTS %s %s" % (arguments.decode(), found.rights), done)
        elif name == b"CREATE":
            box = unquoted(arguments)
            if box in server.mailboxes:
                self.send(tag + " NO [ALREADYEXISTS] there")
            else:
                server.mailboxes[box] = Box()
                self.send(done)
        elif name == b"APPEND":
            self.append(tag, arguments)
        elif name == b"FETCH":
            numbers, _, items = arguments.partition(b" ")
            first, last = (int(n) for n in numbers.split(b":"))
            for number in range(first, last + 1):
                self.fetch(number, self.box.messages[number - 1], items)
            self.send(done)
        elif name == b"UID":
            self.by_uid(tag, arguments)
        elif name == b"LOGOUT":
            self.send("* BYE", done)
        elif name == b"NOOP":
            self.send(done)
        else:
            self.send(tag + " BAD not here")

    def search(self, tag, arguments):
        """UID SEARCH [CHARSET UTF-8] [UNDELETED] [SINCE day] TEXT text."""
        criteria, _, text = arguments.partition(b"TEXT ")
        words = criteria.split()
        if words[:1] == [b"CHARSET"]:
            assert words[1] == b"UTF-8", words
            words = words[2:]
        else:
            assert text.isascii(), text
        since = None
        if b"SINCE" in words:
            since = time.strptime(words[words.index(b"SINCE") + 1].decode(), "%d-%b-%Y")
        found = []
        for uid, data, flags, date in self.box.messages:
            if b"UNDELETED" in words and "\\Deleted" in flags:
                continue
            if since and time.strptime(date[:11], "%d-%b-%Y") < since:
                continue
            if text.decode().lower() in data.decode("utf-8", "replace").lower():
                found.append(str(uid))
        self.send(" ".join(["* SEARCH", *found]), tag + " OK done")

    def by_uid(self, tag, arguments):
        if arguments.split(b" ", 1)[0].upper() == b"SEARCH":
            self.search(tag, arguments.partition(b" ")[2])
            return
        command, uids, rest = arguments.split(b" ", 2)
        command = command.upper()
        wanted = set()
        for part in uids.split(b","):
            first, _, last = part.partition(b":")
            if last == b"*":
                highest = max((m[0] for m in self.box.messages), default=0)
                # "n:*" includes the last message, whatever n is.
                wanted.update(range(min(int(first), highest), highest + 1))
            else:
                wanted.add(int(first))
        chosen = [(n, m) for n, m in enumerate(self.box.messages, 1) if m[0] in wanted]
        if command == b"FETCH":
            for number, found in chosen:
                self.fetch(number, found, rest)
        elif command == b"COPY":
            target = self.server.mailboxes[unquoted(rest)]
            for _, (_, data, flags, date) in chosen:
                target.messages.append([target.next, data, set(flags), date])
                target.next += 1
        elif command == b"STORE":
            if not self.writable:
                self.send(tag + " NO [NOPERM] read-only")
                return
            assert rest == b"+FLAGS.SILENT (\\Deleted)", rest
            for _, found in chosen:
                found[2].add("\\Deleted")
        self.send(tag + " OK done")

    def append(self, tag, arguments):
        found = re.match(
            rb'("(?:\\.|[^"\\])*") \(([^)]*)\) "([^"]*)" \{(\d+)\}\Z', arguments
        )
        name = unquoted(found.group(1))
        box = self.server.mailboxes.get(name)
        if box is None or name == b"Full":
            self.send(tag + " NO [%s] no" % ("OVERQUOTA" if box else "TRYCREATE"))
            return
        self.send("+ go on")
        data = self.rfile.read(int(found.group(4)))
        self.rfile.readline()
        if name == b"Slow":
            time.sleep(8)
        if name != b"Lost":
            flags = set(found.group(2).decode().split())
            box.messages.append([box.next, data, flags, found.group(3).decode()])
            box.next += 1
        if name in (b"Lost", b"Stored-then-lost"):
            self.request.shutdown(socket.SHUT_RDWR)
            return
        self.send(tag + " OK appended")

    def fetch(self, number, found, items):
        uid, data, flags, date = found
        extra = b"FLAGS (%s) " % " ".join(sorted(flags)).encode()
        part = re.search(rb"BODY\.PEEK\[\]<(\d+)\.(\d+)>", items)
        if part:
            start, length = int(part.group(1)), int(part.group(2))
            piece = data[start : start + length]
            head = b'* %d FETCH (UID %d %sINTERNALDATE "%s" BODY[]<%d> {%d}' % (
                number, uid, extra, date.encode(), start, len(piece))
            tail = b")"
        elif b"BODY" in items:
            header = re.split(rb"\r?\n\r?\n", data)[0]
            if b"HEADER.FIELDS" in items:
                fields = re.findall(
                    rb"(?im)^(?:date|from|subject|message-id):.*\n?(?:[ \t].*\n?)*", header + b"\n"
                )
                piece = b"".join(fields) + b"\r\n"
                what = b"HEADER.FIELDS (DATE FROM SUBJECT MESSAGE-ID)"
            else:
                piece, what = header + b"\r\n\r\n", b"HEADER"
            head = b'* %d FETCH (%sINTERNALDATE "%s" RFC822.SIZE %d BODY[%s] {%d}' % (
                number, extra, date.encode(), len(data) + self.server.size_error, what,
                len(piece))
            # The UID after the literal, as some servers send it.
            tail = b" UID %d)" % uid
        else:
            self.send(b"* %d FETCH (UID %d %s)" % (number, uid, extra.strip()))
            return
        self.send(head)
        self.wfile.write(piece)
        self.send(tail)


def tls_context(cert, key):
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(cert, key)
    return context


class Server(socketserver.ThreadingTCPServer):
    daemon_threads = True

    def __init__(self, cert=None, key=None, starttls=False, plain=True):
        super().__init__(("127.0.0.1", 0), Handler)
        self.tls = None
        if cert:
            self.tls = tls_context(cert, key)
        self.starttls, self.plain = starttls, plain
        self.password = PASSWORD
        self.size_error = 0
        self.mailboxes = mailboxes()
        self.log = []
        self.literals = []  # Those of commands other than APPEND.
        self.forbidden = []
        self.unselect = True
        self.log_file = None
        threading.Thread(target=self.serve_forever, daemon=True).start()

    def record(self, line):
        self.log.append(line)
        if self.log_file:
            self.log_file.write(line + b"\n")
            self.log_file.flush()

    @property
    def port(self):
        return self.server_address[1]


if __name__ == "__main__":
    options = argparse.ArgumentParser()
    options.add_argument("--cert")
    options.add_argument("--key")
    options.add_argument("--starttls", action="store_true")
    options.add_argument("--log")
    options.add_argument("--faults", action="store_true")
    options.add_argument("--size-error", type=int, default=0)
    given = options.parse_args()
    server = Server(given.cert, given.key, given.starttls)
    if given.log:
        server.log_file = open(given.log, "wb")
    server.size_error = given.size_error  # Some servers report sizes a little off.
    if given.faults:
        server.mailboxes.update(faults())
    print(server.port, flush=True)
    sys.stdin.read()
