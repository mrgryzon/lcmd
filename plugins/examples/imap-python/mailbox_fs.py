"""The file system "imap": mail folders are folders, messages are files.

A search on the server (search.py) shows as a folder of its own, which is only
read.

Messages can be added (copied in), folders made and messages deleted, which only
sets their \\Deleted flag. Nothing is ever removed for good (no EXPUNGE, and no
CLOSE, which expunges), replaced or renamed, and reading changes nothing: folders
are opened with EXAMINE and messages fetched with BODY.PEEK, so not even the
"seen" flag is set.

A message is named after what it says (see names.message_name), not after its
number on the server, so that it has the same name in every mailbox it is
copied to.

This file is part of lcmd (GPL-3.0-or-later).
"""

import contextlib
import datetime
import email
import email.utils
import hashlib
import imaplib
import re
import ssl
import threading

import lcmd_plugin

import imap_link
import names
import search
from imap_link import ITEMS, checked, fetched, quoted

# How many messages one FETCH of a listing asks for.
PIECE = 200
# How many bytes one FETCH of a message asks for.
BODY_PIECE = 256 * 1024
# The largest message that is read or stored, when the settings do not say.
MAX_MESSAGE_MIB = 256
# How many senders are offered when searching.
MAX_SENDERS = 50
# The flags a copy keeps. Never \Deleted or \Recent.
KEPT = ("\\Seen", "\\Answered", "\\Flagged", "\\Draft")
# Ends the name of a message that is marked as deleted, when those are shown.
DELETED = " (deleted).eml"
TOO_LARGE = "The message is larger than the plugin's settings allow."
# How many messages per mailbox are still looked for after a cancel or a lost
# connection (see Mailbox.store).
MAX_PENDING = 20
# A header field at the start, perhaps after the "From " line of a mailbox file.
_MESSAGE_START = re.compile(rb"\A(?:From [^\n]*\n)?[!-9;-~]+[ \t]*:")


def parsed_date(text):
    """A Date header as a time with a zone, or None."""
    try:
        when = email.utils.parsedate_to_datetime(text)
        if when.tzinfo is None:
            when = when.replace(tzinfo=datetime.timezone.utc)
        when.timestamp()
        return when
    except Exception:  # pylint: disable=broad-except
        return None


def describe(header, size, subject_only=False):
    """(name without ending, digest, sender) of a message, from its header and size alone,
    which a copy keeps. `header`: at least the fields of ITEMS, and the whole
    header when there is no Message-ID."""
    # A header can be as long as a sender likes; the start is enough.
    message = email.message_from_bytes(header[:65536])
    message_id = str(message.get("Message-ID", ""))
    date = str(message.get("Date", ""))
    digest = names.message_digest(message_id, date, size, header)
    when = parsed_date(date)
    day = when.strftime("%Y-%m-%d %H.%M") if when else "0000-00-00 00.00"
    sender = names.raw_text(message.get("From"))
    name, address = email.utils.parseaddr(sender)
    sender = names.header_text(name or address or sender) or "(no sender)"
    subject = names.header_text(message.get("Subject"))
    return names.message_name(day, sender, subject, digest, subject_only), digest, sender


def internal_date(attributes):
    """(as the server wrote it, seconds since 1970) of INTERNALDATE, or None."""
    found = re.search(rb'INTERNALDATE "([^"]*)"', attributes)
    if not found:
        return None
    text = found.group(1).decode("ascii", "replace")
    try:
        when = datetime.datetime.strptime(text.strip(), "%d-%b-%Y %H:%M:%S %z")
        return text, when.timestamp()
    except (ValueError, OverflowError):
        return None


def all_flags(attributes):
    found = re.search(rb"FLAGS \(([^)]*)\)", attributes)
    return found.group(1).decode("ascii", "replace").lower().split() if found else []


def kept_flags(attributes):
    flags = all_flags(attributes)
    return [flag for flag in KEPT if flag.lower() in flags]


def is_deleted(attributes):
    return "\\deleted" in all_flags(attributes)


class Index:
    """The names of the messages of one mailbox, as far as they were listed. Valid
    while the server keeps UIDVALIDITY."""

    def __init__(self, validity):
        self.validity = validity
        self.last = 0  # The highest UID looked at.
        self.names = {}  # {name: uid}
        self.messages = {}  # {uid: (base name, name, entry)}
        self.pinned = {}  # {uid: name}: what lcmd called a message it stored.
        self.aliases = {}  # {name: uid}: names lcmd stored under that are not its own.
        self.deleted = set()  # UIDs marked as deleted.

    def forget_listing(self):
        """For a new listing; what was stored keeps its names."""
        self.last, self.names, self.messages, self.deleted = 0, {}, {}, set()

    def add(self, uid, base, size, modified, deleted=False, show_deleted=False):
        """The entry of a message, or None for a deleted one that is not shown.
        Equal messages are numbered in the order of their UIDs."""
        self.last = max(self.last, uid)
        if deleted:
            self.deleted.add(uid)
            # Its name is free for a new copy.
            self.pinned.pop(uid, None)
            if not show_deleted:
                return None
        else:
            self.deleted.discard(uid)
        name = self.pinned.get(uid)
        if name is None:
            number, taken = 1, set(self.pinned.values())
            while True:
                name = names.numbered_message(base, number)
                if deleted:
                    name = name[: -len(".eml")] + DELETED
                if name not in taken and name not in self.names:
                    break
                number += 1
        # "estimated": some servers report a size that is a little off; lcmd then
        # does not compare it with what arrives.
        entry = lcmd_plugin.entry(name, size, modified=modified, estimated=True)
        self.names[name] = uid
        self.messages[uid] = (base, name, entry)
        return entry

    def drop(self, uid):
        found = self.messages.pop(uid, None)
        if found:
            self.names.pop(found[1], None)

    def stored(self, uid, name):
        """lcmd stored message `uid` as `name`: it must be found under it."""
        base, old, entry = self.messages[uid]
        if re.fullmatch(re.escape(base) + r"( \([0-9]+\))?\.eml", name):
            if self.names.get(name, uid) == uid:
                del self.names[old]
                self.names[name] = uid
                self.pinned[uid] = name
                self.messages[uid] = (base, name, dict(entry, name=name))
                return
        self.aliases[name] = uid

    def find(self, name):
        uid = self.names.get(name)
        if uid is None and self.aliases.get(name) not in self.deleted:
            uid = self.aliases.get(name)
        return uid


class Session:
    """What is kept of one place between requests."""

    def __init__(self, settings, subject_only):
        self.settings = settings
        self.subject_only = subject_only
        self.senders = {}  # Of the messages looked at, as suggestions for a search.
        self.searches = {}  # {(folder, name): {name of a message: where it is}}
        self.lock = threading.Lock()
        self.connection = None
        self.tree = None  # See imap_link.mailbox_tree.
        self.delimiter = None
        self.indexes = {}  # {mailbox: Index}
        # Messages sent to the server without an answer that says whether it has
        # them: {mailbox: [(UIDVALIDITY, UIDs before, base name, lcmd's name)]}.
        self.pending = {}
        # Folders lcmd made under a name that is not the one they are listed with.
        self.folder_aliases = {}

    def close(self):
        if self.connection is not None:
            with contextlib.suppress(OSError):
                self.connection.shutdown()
        self.connection = self.tree = None


class Mailbox(lcmd_plugin.FileSystemPlugin):
    def __init__(self):
        self.sessions = {}  # by the id of lcmd's connection
        self.guard = threading.Lock()
        # Certificates the user said yes to while this program runs, by
        # (connection, host, port). Only "always" is kept longer, by lcmd.
        self.accepted = {}
        # What the bytes of a message do not carry, by its digest: the flags and
        # date it had where it was seen, for a copy into another mailbox.
        self.meta = {}
        # Hashes of the messages read from a server: they are stored as they are.
        self.fetched = set()

    # The connection.

    def kept(self, target):
        """The session of the place, also when it is not connected."""
        settings = dict(target.settings)
        subject_only = target.request.settings.get("names") == "subject"
        with self.guard:
            session = self.sessions.get(target.connection)
            wanted = (settings, subject_only)
            if session is None or (session.settings, session.subject_only) != wanted:
                if session is not None:
                    session.close()
                session = self.sessions[target.connection] = Session(*wanted)
        return session

    @contextlib.contextmanager
    def session(self, target, of_folder=False):
        """The session of the place, connected and logged in, for this request
        alone. lcmd stops a plugin that is idle, so it may be a new one.
        `of_folder`: for a command, which names the password so."""
        session = self.kept(target)
        settings = session.settings
        host = settings.get("host", "").strip()
        with session.lock, imap_link.server_errors(target.request, host):
            if session.connection is not None:
                try:
                    with imap_link.watched(target.request, session.connection):
                        checked(session.connection.noop())
                except (OSError, imaplib.IMAP4.error):
                    session.close()
                    target.request.check_cancelled()
            if session.connection is None:
                session.connection = self.sign_in(target, host, settings, of_folder)
            try:
                with imap_link.watched(target.request, session.connection):
                    yield session
            except (OSError, imaplib.IMAP4.abort):
                session.close()
                raise

    def open_server(self, request, connection_id, host, port, security):
        """A connection with TLS. A certificate the system does not trust is shown
        to the user, and nothing secret is sent before they said yes."""
        try:
            return imap_link.open_connection(host, port, security)
        except ssl.SSLCertVerificationError as error:
            port = port or imap_link.default_port(security)
            shown = imap_link.certificate(host, port, security)
            place = (connection_id, host, port)
            if self.accepted.get(place) != shown:
                # Only what this program saw itself can be called a change.
                changed = place in self.accepted
                self.confirm(request, error, host, port, shown, changed)
                self.accepted[place] = shown
            return imap_link.open_connection(host, port, security, shown)

    def confirm(self, request, error, host, port, shown, changed):
        """Returns when the user accepts the certificate, once or always."""
        pairs = [shown[at : at + 2].upper() for at in range(0, len(shown), 2)]
        text = "The certificate of %s:%d is not trusted: %s." % (host, port, error.verify_message)
        if changed:
            text = "The certificate has changed since you accepted it.\n\n" + text
        text += "\n\nSHA-256 fingerprint:\n%s\n%s" % (":".join(pairs[:16]), ":".join(pairs[16:]))
        # The answer "always" holds for exactly this server and certificate.
        key = hashlib.sha256(("%s\0%d\0%s" % (host, port, shown)).encode()).hexdigest()
        choices = [
            {"id": "once", "label": "Connect once"},
            {"id": "always", "label": "Always trust", "remember": True},
        ]
        try:
            request.ask("certificate " + key, "Certificate not trusted", text, choices)
        except lcmd_plugin.Error as refused:
            if refused.code in ("unsupported", "unknown_method"):
                raise error from None  # No way to ask: the certificate stays refused.
            raise

    def sign_in(self, target, host, settings, of_folder):
        request = target.request
        user = settings.get("user", "")
        port, security = settings.get("port"), settings.get("security")
        if any(c in user + host for c in "\r\n\0"):
            raise lcmd_plugin.Error("invalid_params", "A name with a line break cannot be used.")
        request.progress()

        def connect():
            return self.open_server(request, target.connection, host, port, security)

        connection = connect()
        which = {"of": "folder"} if of_folder else {}
        wrong, lost = False, False
        try:
            while True:
                # lcmd answers with the password it knows, or asks the user (only
                # during filesystem.connect). The plugin keeps no copy.
                password = request.password(
                    prompt="Password of %s on %s" % (user, host), wrong=wrong, **which
                )
                request.progress()
                try:
                    if imap_link.log_in(connection, user, password):
                        return connection
                    wrong = True
                except (OSError, imaplib.IMAP4.abort):
                    if lost:
                        raise
                    lost = True  # The server gave up while the user typed: once more.
                with contextlib.suppress(OSError):
                    connection.shutdown()
                connection = None
                connection = connect()
        except BaseException:
            if connection is not None:
                with contextlib.suppress(OSError):
                    connection.shutdown()
            raise

    # Folders and messages.

    def tree(self, session, path=()):
        """The mailboxes, asked again when `path` is not among those known."""
        if session.tree is None or (path and path not in session.tree):
            data = checked(session.connection.list('""', "*"))
            session.tree, session.delimiter = imap_link.mailbox_tree(data)
        return session.tree

    def folder(self, session, path):
        """(mailbox, selectable) of a folder, or None."""
        return self.tree(session, path).get(path) or session.folder_aliases.get(path)

    def examine(self, session, mailbox):
        """Opens a mailbox read-only: (how many messages, its index)."""
        data = checked(session.connection.select(quoted(mailbox), readonly=True))
        validity = session.connection.response("UIDVALIDITY")[1][-1]
        index = session.indexes.get(mailbox)
        if index is None or index.validity != validity:
            index = session.indexes[mailbox] = Index(validity)
        return int(data[0] or 0), index

    def add(self, session, index, data):
        """Puts the messages of a FETCH of ITEMS into the index; their entries."""
        found = []
        for attributes, header in fetched(data):
            uid = re.search(rb"\bUID (\d+)", attributes)
            size = re.search(rb"\bRFC822\.SIZE (\d+)", attributes)
            date = internal_date(attributes)
            # Servers may report changed flags at any time: nothing to add.
            if uid and size:
                found.append((int(uid.group(1)), int(size.group(1)), date, attributes, header))
        # Without a Message-ID the digest needs the whole header.
        bare = [str(f[0]) for f in found if b"\nmessage-id:" not in b"\n" + f[4].lower()]
        headers = {}
        if bare:
            answer = session.connection.uid("FETCH", ",".join(bare), "(BODY.PEEK[HEADER])")
            for attributes, header in fetched(checked(answer)):
                uid = re.search(rb"\bUID (\d+)", attributes)
                if uid and b"BODY[HEADER]" in attributes:
                    headers[int(uid.group(1))] = header
        entries = []
        for uid, size, date, attributes, header in found:
            if uid in index.messages:
                continue
            base, digest, sender = describe(headers.get(uid, header), size, session.subject_only)
            if len(session.senders) < MAX_SENDERS:
                session.senders[sender] = True
            if date:
                self.meta[digest] = (date[0], kept_flags(attributes))
            entry = index.add(
                uid,
                base,
                size,
                date and date[1],
                is_deleted(attributes),
                bool(session.settings.get("show_deleted")),
            )
            if entry:
                entries.append(entry)
        return entries

    def scan(self, request, session, count, index):
        """Lists the examined mailbox anew, yielding entries as they come."""
        index.forget_listing()
        for first in range(1, count + 1, PIECE):
            request.check_cancelled()
            numbers = "%d:%d" % (first, min(first + PIECE - 1, count))
            data = checked(session.connection.fetch(numbers, ITEMS))
            yield from self.add(session, index, data)

    def refresh(self, request, session, mailbox):
        """The index of a mailbox with all that arrived since it was looked at."""
        count, index = self.examine(session, mailbox)
        if not index.last:
            for _ in self.scan(request, session, count, index):
                pass
        elif count:
            # "n:*" always includes the last message; add() leaves out known ones.
            data = session.connection.uid("FETCH", "%d:*" % (index.last + 1), ITEMS)
            self.add(session, index, checked(data))
        self.settle(session, mailbox, index)
        return index

    def message(self, request, session, mailbox, name):
        """(uid, entry) of the message with exactly this name, or None."""
        _, index = self.examine(session, mailbox)
        for attempt in (1, 2):
            uid = index.find(name)
            if uid in index.messages:
                # Another program may have removed or marked it: look again.
                data = checked(session.connection.uid("FETCH", str(uid), ITEMS))
                # It keeps its name, also when an equal one before it is gone.
                keep = uid not in index.pinned and uid not in index.deleted
                if keep:
                    index.pinned[uid] = index.messages[uid][1]
                index.drop(uid)
                self.add(session, index, data)
                if keep:
                    index.pinned.pop(uid, None)
                if index.find(name) == uid and uid in index.messages:
                    return uid, index.messages[uid][2]
            if attempt == 1:
                index = self.refresh(request, session, mailbox)
        return None

    def folder_at(self, session, path):
        """folder() for a path that may be a message's: a name of one is never one
        of a listed folder (see folder_name), so the list is not asked again."""
        if path[-1].endswith(".eml"):
            return self.tree(session).get(path) or session.folder_aliases.get(path)
        return self.folder(session, path)

    def find(self, request, session, path):
        """The entry of a path, and for a message (mailbox, uid), whose mailbox is
        then the one examined."""
        if path and search.decode(path[-1]):
            return lcmd_plugin.entry(path[-1], folder=True), None
        if len(path) > 1 and search.decode(path[-2]):
            return search.message(self, request, session, path[:-2], path[-2], path[-1])
        parent = self.folder(session, path[:-1]) if len(path) > 1 else None
        found = self.folder_at(session, path)
        if found:
            return lcmd_plugin.entry(path[-1], folder=True), None
        if parent and parent[1]:
            message = self.message(request, session, parent[0], path[-1])
            if message:
                return dict(message[1], name=path[-1]), (parent[0], message[0])
        raise lcmd_plugin.Error("not_found", "There is no such message or folder.")

    # Reading.

    def connect(self, target):
        with self.session(target):
            pass

    def list(self, target):
        path = tuple(target.names)
        with self.session(target) as session:
            if path and search.decode(path[-1]):
                results = search.results(self, target.request, session, path[:-1], path[-1])
                for _, _, _, entry in results.values():
                    yield entry
                return []  # Nothing can be changed here.
            session.tree = None  # A listing shows what is there now.
            tree = self.tree(session, path)
            folder = self.folder(session, path) if path else None
            if path and not folder:
                raise lcmd_plugin.Error("not_found", "There is no such mail folder.")
            for name in tree:
                if name[:-1] == path:
                    yield lcmd_plugin.entry(name[-1], folder=True)
            if folder and folder[1]:
                count, index = self.examine(session, folder[0])
                yield from self.scan(target.request, session, count, index)
        return None

    def stat(self, target):
        with self.session(target) as session:
            return self.find(target.request, session, tuple(target.names))[0]

    def read(self, target, offset, length):
        # Without "ranges" in the manifest, lcmd reads whole files.
        with self.session(target) as session:
            entry, where = self.find(target.request, session, tuple(target.names))
            if where is None:
                raise lcmd_plugin.Error("unsupported", "This is a folder.")
            if entry["size"] > largest(target.request):
                raise lcmd_plugin.Error("unsupported", TOO_LARGE)
            uid = str(where[1])
            start, seen = 0, hashlib.sha256()
            while True:
                target.request.check_cancelled()
                more = "" if start else "FLAGS INTERNALDATE "
                items = "(%sBODY.PEEK[]<%d.%d>)" % (more, start, BODY_PIECE)
                data = checked(session.connection.uid("FETCH", uid, items))
                answers = [a for a in fetched(data) if b"BODY[]" in a[0]]
                if not answers:
                    raise lcmd_plugin.Error("not_found", "The message is gone.")
                piece = answers[0][1]
                seen.update(piece)
                if not start:
                    first, date = answers[0], internal_date(answers[0][0])
                if piece:
                    yield piece
                start += len(piece)
                if len(piece) < BODY_PIECE:
                    break
            # Remembered for a copy of exactly these bytes into a mailbox.
            self.fetched.add(seen.digest())
            # And where they come from, whatever another mailbox says of them.
            if date:
                digest = describe(header_of(first[1]), start)[1]
                self.meta[digest] = (date[0], kept_flags(first[0]))

    # Adding.

    def destination(self, request, session, path):
        """The mailbox a message may be stored in as `path`, or an error."""
        folder = self.folder(session, path[:-1]) if len(path) > 1 else None
        if len(path) > 1 and not folder:
            raise lcmd_plugin.Error("not_found", "There is no such mail folder.")
        if not folder or not folder[1]:
            raise lcmd_plugin.Error(
                "unsupported",
                "This folder holds only folders: a message cannot be put here.",
            )
        mailbox = folder[0]
        if "ACL" in session.connection.capabilities:
            status, data = session.connection.myrights(quoted(mailbox))
            if status == "OK" and data[0] and b"i" not in data[0].split()[-1]:
                raise lcmd_plugin.Error(
                    "permission_denied", "You may not add messages to this folder."
                )
        if self.folder_at(session, path) or self.message(request, session, mailbox, path[-1]):
            raise lcmd_plugin.Error(
                "already_exists", "It exists already; messages are never replaced."
            )
        return mailbox

    def store(self, target, path, base, mailbox, send):
        """Runs `send`, which adds the message `base` to `mailbox`, and makes sure it
        is found as path[-1]. Returns only once the server has said OK.

        When the connection breaks, or lcmd cancels and the command is broken off,
        the server may have stored the message all the same. That is looked up, so
        that trying again never makes a second one: at once after a lost connection,
        and with the next request that looks for a message after a cancel, which
        leaves no time to sign in again."""
        request, sent = target.request, None
        try:
            with self.session(target) as session:
                before = set(self.refresh(request, session, mailbox).messages)
                request.check_cancelled()
                index = session.indexes[mailbox]
                sent = (index.validity, before, base, path[-1])
                waiting = session.pending.setdefault(mailbox, [])
                waiting.append(sent)
                del waiting[:-MAX_PENDING]
                try:
                    send(session.connection)
                except lcmd_plugin.Error:
                    self.forget(session, mailbox, sent)  # The server said no.
                    raise
                self.adopt(request, session, mailbox, sent)
        except lcmd_plugin.Error as error:
            if error.code != "unavailable" or sent is None or request.cancelled:
                raise
            with self.session(target) as session:
                if not self.adopt(request, session, mailbox, sent):
                    raise error

    def adopt(self, request, session, mailbox, sent):
        """Finds the message just stored and remembers it under lcmd's name."""
        index = self.refresh(request, session, mailbox)
        if self.found(index, sent):
            self.forget(session, mailbox, sent)
            return True
        return False

    def settle(self, session, mailbox, index):
        """Looks for the messages whose fate was not known."""
        for sent in list(session.pending.get(mailbox, ())):
            if self.found(index, sent):
                self.forget(session, mailbox, sent)

    def forget(self, session, mailbox, sent):
        """What was looked for under this name needs no looking for anymore."""
        waiting = session.pending.get(mailbox, [])
        waiting[:] = [other for other in waiting if other[3] != sent[3]]

    def found(self, index, sent):
        """Whether the message of `sent` is in the mailbox; then it gets its name."""
        validity, before, base, name = sent
        if index.validity != validity:
            return False
        new = [(uid, found[0]) for uid, found in sorted(index.messages.items()) if uid not in before]
        # The digest ends the name. A server may report another size than was
        # sent, and so another digest: then the rest of the name has to do.
        for length in (len(base), len(base) - len(" [0123456789]")):
            for uid, other in new:
                if other[:length] == base[:length]:
                    index.stored(uid, name)
                    return True
        return False

    def write(self, target, data):
        path = tuple(target.names)
        search.refuse_changes(path)
        limit = largest(target.request)
        subject_only = target.request.settings.get("names") == "subject"
        with self.session(target) as session:
            # Said before a byte goes to the server.
            mailbox = self.destination(target.request, session, path)
        content = bytearray()
        for piece in data:
            content += piece
            if len(content) > limit:
                raise lcmd_plugin.Error("no_space", TOO_LARGE)
        content = bytes(content)
        if not _MESSAGE_START.match(content):
            raise lcmd_plugin.Error(
                "invalid_data", "This is not an e-mail message: it has no header."
            )
        if hashlib.sha256(content).digest() not in self.fetched:
            # A file of this computer: IMAP wants CR LF at the end of a line.
            content = re.sub(rb"(?<!\r)\n", b"\r\n", content)
        header = header_of(content)
        base, digest, _ = describe(header, len(content), subject_only)
        date, flags = self.meta.get(digest) or (None, ["\\Seen"])
        if date is None:
            found = email.message_from_bytes(header[:65536]).get("Date", "")
            date = parsed_date(str(found)) or datetime.datetime.now(datetime.timezone.utc)
            date = imaplib.Time2Internaldate(date)
        else:
            date = '"%s"' % date
        self.meta[digest] = (date.strip('"'), flags)
        self.store(
            target, path, base, mailbox,
            lambda connection: imap_link.append(connection, mailbox, flags, date, content),
        )

    def remove(self, target, folder):
        """Marks a message as deleted (\\Deleted). Nothing is expunged."""
        path = tuple(target.names)
        search.refuse_changes(path)
        with self.session(target) as session:
            where = None
            if not folder:
                where = self.find(target.request, session, path)[1]
            if where is None:
                # lcmd does not ask: the manifest has no "remove_folder".
                raise lcmd_plugin.Error("unsupported", "Mail folders are not deleted.")
            mailbox, uid = where
            index = session.indexes[mailbox]
            if uid in index.deleted:
                raise lcmd_plugin.Error(
                    "unsupported",
                    "It is marked as deleted already. A mail program removes it for good.",
                )
            self.mark_deleted(session.connection, mailbox, index.validity, uid)
            index.drop(uid)
            index.pinned.pop(uid, None)
            index.deleted.add(uid)
            if session.settings.get("show_deleted"):
                self.add(session, index, checked(session.connection.uid("FETCH", str(uid), ITEMS)))

    def mark_deleted(self, connection, mailbox, validity, uid):
        """UID STORE +FLAGS (\\Deleted), in a folder opened for writing."""
        read_only = lcmd_plugin.Error("permission_denied", "This folder is read-only.")
        try:
            checked(connection.select(quoted(mailbox)))
        except imaplib.IMAP4.readonly:  # A kind of "abort", but the connection is fine.
            connection.select(quoted(mailbox), readonly=True)
            raise read_only from None
        try:
            if connection.response("UIDVALIDITY")[1][-1] != validity:
                raise lcmd_plugin.Error("not_found", "The folder has changed. Refresh it.")
            permanent = connection.response("PERMANENTFLAGS")[1][-1]
            # Without this answer every flag can be kept (RFC 3501).
            if permanent is not None and b"\\deleted" not in permanent.lower():
                raise lcmd_plugin.Error(
                    "unsupported", "Messages in this folder cannot be marked as deleted."
                )
            status, answer = connection.uid("STORE", str(uid), "+FLAGS.SILENT", "(\\Deleted)")
            if status != "OK":
                raise imap_link.refused(answer)
            data = checked(connection.uid("FETCH", str(uid), "(UID FLAGS)"))
            if not any(
                re.search(rb"\bUID %d\b" % uid, a) and is_deleted(a) for a, _ in fetched(data)
            ):
                raise lcmd_plugin.Error("io", "The server did not mark the message as deleted.")
        finally:
            # Out of the folder that can be written to. Never CLOSE: it expunges.
            with contextlib.suppress(OSError, imaplib.IMAP4.error):
                if "UNSELECT" in connection.capabilities:
                    connection.unselect()
                else:
                    connection.select(quoted(mailbox), readonly=True)

    def copy(self, target, to):
        """Within one mailbox account the server copies by itself (UID COPY), which
        keeps the flags and the date."""
        path = tuple(name for name in to.split("/") if name)
        search.refuse_changes(path)
        if any(search.decode(name) for name in target.names):
            raise lcmd_plugin.Error("unsupported", "Copied by reading it.")
        with self.session(target) as session:
            where = self.find(target.request, session, tuple(target.names))[1]
            if where is None:
                raise lcmd_plugin.Error("unsupported", "Folders are copied one by one.")
            if where[1] in session.indexes[where[0]].deleted:
                # UID COPY would carry \\Deleted along: lcmd reads and writes instead.
                raise lcmd_plugin.Error("unsupported", "Copied by reading it.")
            mailbox = self.destination(target.request, session, path)
            base = session.indexes[where[0]].messages[where[1]][0]

        def send(connection):
            checked(connection.select(quoted(where[0]), readonly=True))
            status, answer = connection.uid("COPY", str(where[1]), quoted(mailbox))
            if status != "OK":
                raise imap_link.refused(answer)

        self.store(target, path, base, mailbox, send)

    def create_folder(self, target):
        path = tuple(target.names)
        search.refuse_changes(path)
        with self.session(target) as session:
            if self.folder(session, path):
                raise lcmd_plugin.Error("already_exists", "The folder exists already.")
            parent = self.folder(session, path[:-1]) if len(path) > 1 else None
            if len(path) > 1 and not parent:
                raise lcmd_plugin.Error("not_found", "There is no such mail folder.")
            text = names.folder_text(path[-1])
            delimiter = (session.delimiter or b"").decode("ascii", "replace")
            if any(ord(c) < 32 or ord(c) == 127 for c in text):
                raise lcmd_plugin.Error("invalid_params", "A folder cannot have this name.")
            if delimiter and delimiter in text:
                raise lcmd_plugin.Error(
                    "invalid_params",
                    'A folder name cannot contain "%s" on this server.' % delimiter,
                )
            if parent and not delimiter:
                raise lcmd_plugin.Error("unsupported", "This server has no subfolders.")
            mailbox = names.encode_utf7(text).encode("ascii", "replace")
            if parent:
                mailbox = parent[0] + session.delimiter + mailbox
            status, data = session.connection.create(quoted(mailbox))
            if status != "OK":
                raise imap_link.refused(data)
            session.tree = None
            if path not in self.tree(session, path):
                session.folder_aliases[path] = (mailbox, True)


def largest(request):
    """The largest message to read or store, in bytes."""
    return request.settings.get("max_message_mib", MAX_MESSAGE_MIB) * 1024 * 1024


def header_of(content):
    """The header of a message, up to and with the empty line."""
    found = re.search(rb"\r?\n\r?\n", content)
    return content[: found.end()] if found else content
