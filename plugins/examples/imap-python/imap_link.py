"""Talking to an IMAP server with imaplib: TLS, login, cancelling, errors and
the answers of FETCH and LIST.

This file is part of lcmd (GPL-3.0-or-later).
"""

import contextlib
import hashlib
import imaplib
import re
import select
import socket
import ssl
import threading
import time

import lcmd_plugin

import names

# Seconds a single read or write of the socket may take.
TIMEOUT = 20
# What a listing needs to know of each message.
ITEMS = (
    "(UID FLAGS RFC822.SIZE INTERNALDATE "
    "BODY.PEEK[HEADER.FIELDS (DATE FROM SUBJECT MESSAGE-ID)])"
)

_LIST = re.compile(rb'\((?P<flags>[^)]*)\) (?:NIL|"(?P<delimiter>\\?.)") (?P<name>.*)\Z', re.S)


def quoted(value):
    """Bytes as a quoted string of IMAP. A line break would start a new command,
    so it is refused."""
    if any(byte in value for byte in b"\r\n\0"):
        raise lcmd_plugin.Error("invalid_params", "A name with a line break cannot be used.")
    return b'"' + value.replace(b"\\", b"\\\\").replace(b'"', b'\\"') + b'"'


class Socket(ssl.SSLSocket):
    """A socket whose shutdown() ends a read that waits in another thread. On
    Windows the system does not do that: the read goes on until the server says
    something, and lcmd stops a plugin that does not answer a cancel."""

    broken = False

    def shutdown(self, how):
        self.broken = True
        super().shutdown(how)

    def recv_into(self, *arguments):
        end = time.monotonic() + (self.gettimeout() or TIMEOUT)
        while not self.broken and not self.pending():
            if select.select([self], [], [], 0.25)[0]:
                break
            if time.monotonic() > end:
                raise TimeoutError("timed out")
        if self.broken:
            raise ConnectionAbortedError("The connection was broken off.")
        return super().recv_into(*arguments)


def default_port(security):
    return 143 if security == "starttls" else 993


def fingerprint(connection):
    """The SHA-256 of the certificate the server showed for this connection."""
    return hashlib.sha256(connection.sock.getpeercert(binary_form=True)).hexdigest()


def certificate(host, port, security):
    """The fingerprint of a certificate that was not trusted. Nothing but the
    handshake goes over this connection, which is then closed."""
    connection = _connect(host, port, security, verify=False)
    try:
        return fingerprint(connection)
    finally:
        with contextlib.suppress(OSError):
            connection.shutdown()


def open_connection(host, port, security, accepted=None):
    """A connection with TLS, not yet logged in. The certificate is checked
    against the system's authorities, or with `accepted`, the fingerprint the
    user said yes to, must be exactly that one."""
    connection = _connect(host, port, security, verify=accepted is None)
    if accepted is not None and fingerprint(connection) != accepted:
        with contextlib.suppress(OSError):
            connection.shutdown()
        raise lcmd_plugin.Error(
            "unavailable", "%s showed another certificate than the accepted one." % host
        )
    return connection


def _connect(host, port, security, verify):
    context = ssl.create_default_context()
    context.sslsocket_class = Socket
    if not verify:  # The caller compares the fingerprint before anything secret.
        context.check_hostname = False
        context.verify_mode = ssl.CERT_NONE
    if security == "starttls":
        connection = imaplib.IMAP4(host, port or default_port(security), timeout=TIMEOUT)
        try:
            # Raises when the server does not offer it: never go on without TLS.
            connection.starttls(context)
        except BaseException:
            # A failed handshake leaves no socket to shut down.
            with contextlib.suppress(OSError):
                connection.shutdown()
            raise
        return connection
    return imaplib.IMAP4_SSL(
        host, port or default_port(security), ssl_context=context, timeout=TIMEOUT
    )


def log_in(connection, user, password):
    """Logs in; False when the server refuses. No error here may carry the
    password, so nothing of what went wrong is passed on."""
    if any(c in password for c in "\r\n\0"):
        return False  # Never sent: it would start a new command.
    if connection.state == "AUTH":
        return True  # The server knew us already (PREAUTH).
    try:
        if "AUTH=PLAIN" in connection.capabilities:
            # Takes any characters, without quoting.
            answer = ("\0%s\0%s" % (user, password)).encode("utf-8")
            connection.authenticate("PLAIN", lambda _: answer)
        elif password.isascii():
            connection.login(quoted(user.encode("utf-8")), password)
        else:
            raise lcmd_plugin.Error(
                "io", "This server only takes passwords without accented letters."
            )
    except imaplib.IMAP4.abort:
        raise
    except imaplib.IMAP4.error:
        return False
    # Some abilities (ACL) are only told to who has logged in.
    with contextlib.suppress(imaplib.IMAP4.error):
        data = checked(connection.capability())
        connection.capabilities = tuple(data[-1].decode("ascii", "replace").upper().split())
    return True


@contextlib.contextmanager
def watched(request, connection):
    """While the block talks to the server: tells lcmd that the request goes on,
    and breaks off a command that does not end after lcmd cancelled it."""
    done = threading.Event()

    def watch():
        waited, cancelled = 0, 0
        while not done.wait(0.25):
            waited += 1
            if request.cancelled:
                cancelled += 1
                # A second to end by itself, which keeps the connection.
                if cancelled > 4:
                    with contextlib.suppress(OSError):
                        connection.sock.shutdown(socket.SHUT_RDWR)
                    return
            elif waited % 20 == 0:
                with contextlib.suppress(lcmd_plugin.Cancelled):
                    request.progress()

    thread = threading.Thread(target=watch, daemon=True)
    thread.start()
    try:
        yield
    finally:
        done.set()
        thread.join()


@contextlib.contextmanager
def server_errors(request, host):
    """Turns what can go wrong with a server into errors for lcmd."""
    try:
        yield
        return
    except lcmd_plugin.Error:
        raise
    except ssl.SSLCertVerificationError as error:
        code, text = "unavailable", "The certificate of %s is not trusted: %s." % (
            host,
            error.verify_message,
        )
    except ssl.SSLError as error:
        code, text = "unavailable", "TLS with %s failed: %s." % (host, error.reason)
    except TimeoutError:
        code, text = "unavailable", "%s did not answer in time." % host
    except OSError as error:
        code, text = "unavailable", "%s cannot be reached: %s." % (host, error.strerror or error)
    except imaplib.IMAP4.abort:
        code, text = "unavailable", "The connection to %s was lost." % host
    except imaplib.IMAP4.error as error:
        code, text = "io", "%s answered with an error: %s" % (host, str(error)[:200])
    request.check_cancelled()  # A cancelled command fails like a lost connection.
    raise lcmd_plugin.Error(code, text)


def checked(answer):
    """The data of an answer of imaplib, which returns NO instead of raising."""
    status, data = answer
    if status != "OK":
        text = data[0].decode("utf-8", "replace") if data and data[0] else status
        raise imaplib.IMAP4.error(text)
    return data


def fetched(data):
    """The answers of a FETCH as pairs of the attributes and the literal. imaplib
    gives a pair for a literal and then the rest of the line on its own."""
    attributes, literal = None, b""
    for item in data:
        line = item[0] if isinstance(item, tuple) else item
        if line is None:
            continue
        if re.match(rb"\d+ \(", line):
            if attributes is not None:
                yield attributes, literal
            attributes, literal = line, b""
        elif attributes is not None:
            attributes += b" " + line
        if isinstance(item, tuple):
            literal += item[1]
    if attributes is not None:
        yield attributes, literal


def mailbox_tree(data):
    """The answer of LIST as ({path: (mailbox, selectable)}, delimiter): `path` is
    a tuple of folder names, `mailbox` the server's name in bytes. A folder that
    only holds folders is not selectable."""
    found = []
    for item in data:
        if isinstance(item, tuple):  # The name came as a literal.
            line, literal = item
            match = _LIST.match(line)
            name = literal
        else:
            match = _LIST.match(item or b"")
            name = match and match["name"]
            if name and name.startswith(b'"') and name.endswith(b'"'):
                name = re.sub(rb"\\(.)", rb"\1", name[1:-1])
        if match:
            delimiter = match["delimiter"] and match["delimiter"][-1:]
            flags = match["flags"].lower().split()
            selectable = not {rb"\noselect", rb"\nonexistent"} & set(flags)
            found.append((name, delimiter, selectable))
    tree, shown, separator = {}, {}, None
    for name, delimiter, selectable in sorted(found, key=lambda one: one[0]):
        separator = separator or delimiter
        parts = name.split(delimiter) if delimiter else [name]
        if len(parts) > 1 and not parts[-1]:
            parts.pop()
        path = ()
        for depth in range(len(parts)):
            raw = (delimiter or b"").join(parts[: depth + 1])
            if (path, raw) not in shown:
                text = names.decode_utf7(parts[depth].decode("utf-8", "replace"))
                if depth == 0 and text.upper() == "INBOX":
                    text = "INBOX"
                text = names.folder_name(text)
                number, plain = 1, text
                while path + (text,) in tree:  # Two names that decode alike.
                    number += 1
                    text = "%s (%d)" % (plain, number)
                shown[path, raw] = path + (text,)
                tree[path + (text,)] = (raw, False)
            path = shown[path, raw]
        if selectable:
            tree[path] = (name, True)
    return tree, separator


def refused(data):
    """The error for a NO that answers adding a message or a folder."""
    text = data[0].decode("utf-8", "replace") if data and data[0] else ""
    upper = text.upper()
    for word, code, message in (
        ("[OVERQUOTA]", "no_space", "The mailbox is full."),
        ("[TOOBIG]", "no_space", "The message is too large for the server."),
        ("[NOPERM]", "permission_denied", "You may not do this in this folder."),
        ("[ALREADYEXISTS]", "already_exists", "The folder exists already."),
    ):
        if word in upper:
            return lcmd_plugin.Error(code, message)
    return lcmd_plugin.Error("io", "The server refused: %s" % text[:200])


def append(connection, mailbox, flags, date, message):
    """APPEND with the bytes exactly as they are. IMAP4.append() would turn every
    line end into CR LF, so the literal is handed over by hand."""
    connection.literal = message
    # A large message takes its time; watched() still breaks off a cancel.
    connection.sock.settimeout(10 * 60)
    try:
        status, data = connection.xatom(
            "APPEND", quoted(mailbox), "(%s)" % " ".join(flags), date
        )
    finally:
        connection.literal = None
        with contextlib.suppress(OSError):
            connection.sock.settimeout(TIMEOUT)
    if status != "OK":
        raise refused(data)
