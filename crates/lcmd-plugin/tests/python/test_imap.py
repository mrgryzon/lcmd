"""Unit tests of the IMAP sample plugin (plugins/examples/imap-python). The test
`tests/imap.rs` copies the plugin next to this file and runs it."""

import email.message
import imaplib
import os
import shutil
import socket
import ssl
import subprocess
import tempfile
import threading
import time
import unittest
from unittest import mock

import lcmd_plugin

import fake_imap
import mailbox_fs
import names
import search


class Names(unittest.TestCase):
    def test_modified_utf7(self):
        self.assertEqual(names.decode_utf7("Entw&APw-rfe"), "Entwürfe")
        self.assertEqual(names.decode_utf7("&ZeVnLIqe- &- x"), "日本語 & x")
        self.assertEqual(names.decode_utf7("broken&***-"), "broken&***-")
        self.assertEqual(names.decode_utf7("open&AAA"), "open&AAA")

    def test_folder_names_are_reversible_and_never_those_of_messages(self):
        given = ["a/b", "a%2Fb", ".", "..", "x.eml", "x%2Eeml", "tab\there", ""]
        found = [names.folder_name(name) for name in given]
        self.assertEqual(len(set(found)), len(given))
        for name in found:
            self.assertNotIn("/", name)
            self.assertNotIn(name, ("", ".", ".."))
            self.assertFalse(name.lower().endswith(".eml"))

    def test_message_names_are_safe_and_short(self):
        base = names.message_name("2026-01-05 11.30", "a/b\\c" * 40, "ź\r\n\0\u202e" * 200, "0" * 10)
        name = names.numbered_message(base, 99999)[: -len(".eml")] + " (deleted).eml"
        self.assertLessEqual(len(name.encode()), names.MAX_NAME)
        self.assertEqual(name, lcmd_plugin.safe_name(name))
        self.assertNotIn("\u202e", name)
        self.assertIn("(no subject)", names.message_name("d", "s", "", "1" * 10))

    def test_the_name_follows_the_message_alone(self):
        def digest(message_id, header=b"A: 1", size=10):
            return names.message_digest(message_id, "Mon, 05 Jan 2026", size, header)

        self.assertEqual(digest("<a@b>", b"A: 1"), digest(" <a@b> ", b"B: 2"))
        self.assertNotEqual(digest("<a@b>"), digest("<a@b>", size=11))
        self.assertNotEqual(digest("", b"A: 1"), digest("", b"A: 2"))
        self.assertEqual(digest("", b"A: 1\r\n\r\n"), digest("", b"A: 1"))

    def test_utf7_there_and_back(self):
        for text in ("Entwürfe", "a & b", "日本語", "\U0001f600x", "plain"):
            self.assertEqual(names.decode_utf7(names.encode_utf7(text)), text)
        for text in ("a/b", "x.eml", "50%", "50%41", "."):
            self.assertEqual(names.folder_text(names.folder_name(text)), text)
        self.assertEqual(names.folder_text("50%41"), "50%41")

    def test_two_of_a_name_are_numbered(self):
        taken = set()
        self.assertEqual(
            [names.numbered(n, taken) for n in ("a.eml", "A.eml", "a.eml")],
            ["a.eml", "A (2).eml", "a (3).eml"],
        )

    def test_headers(self):
        self.assertEqual(names.header_text("=?iso-8859-2?q?=BF?= x"), "ż x")
        self.assertEqual(names.header_text("=?nothing?q?a?="), "a")
        self.assertIsInstance(names.header_text("=?utf-8?b?!!!?="), str)

    def test_raw_bytes_in_headers(self):
        def named(sender, subject):
            header = b"From: %s\r\nSubject: %s\r\nMessage-ID: <a@b>\r\n\r\n" % (sender, subject)
            name = mailbox_fs.describe(header, 10)[0]
            self.assertEqual(name, lcmd_plugin.safe_name(name))
            self.assertNotIn("\0", name)
            return name[len("0000-00-00 00.00 ") : -len(" [0123456789]")]

        utf8 = "Zażółć 日本".encode()
        self.assertEqual(named("Łukasz <l@x>".encode(), utf8), "Łukasz - Zażółć 日本")
        self.assertEqual(named('"Żuk, Ł" <l@x>'.encode(), b"a"), "Żuk, Ł - a")
        self.assertEqual(named("ł@x".encode(), b"a"), "ł@x - a")
        # Not UTF-8: only the broken bytes are lost.
        self.assertEqual(named(b"A\xff <a@x>", b"b\xe9c"), "A\ufffd - b\ufffdc")
        self.assertEqual(named(b"\xff\xfe <a@x>", b"\xc5"), "\ufffd\ufffd - \ufffd")
        # Control characters (also C1 ones) and those that turn text around.
        self.assertEqual(
            named(b"a\x01b <a@x>", "ż\0\x07\x1b[1m\x7f\x85\u202ey\r\n  z".encode()),
            "ab - ż[1m y z",
        )
        self.assertEqual(named("ż/.. <a@x>".encode(), "../../ż/etc".encode()), "ż_.. - .._.._ż_etc")
        self.assertEqual(named("..".encode(), "..".encode()), ".. - ..")
        # Encoded words among raw bytes.
        self.assertEqual(
            named("=?utf-8?q?=C5=81?= ż <a@x>".encode(), "ż =?iso-8859-2?q?=BF=2F?= ź".encode()),
            "Ł ż - ż ż_ ź",
        )
        self.assertEqual(
            names.header_text(email.message_from_bytes(b"Subject: \xc5\xbc\r\n\r\n")["Subject"]), "ż"
        )


class Request:
    """What the plugin uses of a request of lcmd."""

    cancelled = False
    features = ("forms",)

    def __init__(self, *passwords):
        self.passwords = list(passwords)
        self.asked = []
        self.settings = {}  # Of the settings page of the plugin.
        self.of = []
        self.answers = []  # To the certificate question: a choice, or an error code.
        self.questions = []
        self.forms = []  # (fields, errors) of each form shown.
        self.filled = []  # What the user fills in, or None to cancel.
        self.server = None

    def ask(self, key, title, text, choices):
        # Nothing secret may have gone to the server before the answer.
        sent = b"\n".join(self.server.log).upper() if self.server else b""
        assert b"AUTHENTICATE" not in sent and b"LOGIN" not in sent, sent
        assert not self.asked, "a password was asked before the certificate"
        self.questions.append((key, title, text, choices))
        answer = self.answers.pop(0)
        if answer not in ("once", "always"):
            raise lcmd_plugin.Error(answer, "no answer")
        return answer

    def form(self, key, fields, ok=None, values=None, errors=None):
        self.forms.append((fields, errors))
        answers = self.filled.pop(0)
        if answers is None:
            raise lcmd_plugin.Error("cancelled", "cancelled")
        return answers

    def password(self, prompt=None, wrong=False, of=None):
        self.of.append(of)
        self.asked.append(wrong)
        if not self.passwords:
            raise lcmd_plugin.Error("password_required", "none")
        # lcmd keeps the last one and answers with it again.
        return self.passwords.pop(0) if len(self.passwords) > 1 else self.passwords[0]

    def progress(self):
        pass

    def check_cancelled(self):
        if self.cancelled:
            raise lcmd_plugin.Cancelled()


def plain_connection(host, port, security):
    return imaplib.IMAP4(host, port, timeout=5)


FIRST = "2026-01-05 10.00 Ann - First"
FILES = "2026-10-05 10.00 Józef - Files_and_ more"
NEW = b"Subject: new\r\nFrom: me@example.org\r\nMessage-ID: <new@x>\r\n\r\nbody\r\n"


class Server(unittest.TestCase):
    """The plugin against the scripted server, without TLS."""

    def setUp(self):
        self.server = fake_imap.Server()
        self.server.mailboxes.update(fake_imap.faults())
        self.plugin = mailbox_fs.Mailbox()
        self.patch = mock.patch.object(mailbox_fs.imap_link, "open_connection", plain_connection)
        self.patch.start()
        self.request = Request(fake_imap.PASSWORD)

    def tearDown(self):
        self.patch.stop()
        for session in self.plugin.sessions.values():
            session.close()
        self.server.shutdown()
        self.server.server_close()
        self.assertEqual(self.server.forbidden, [])

    def target(self, path, **settings):
        settings = {"host": "127.0.0.1", "port": self.server.port,
                    "user": fake_imap.USER, **settings}
        params = {"scheme": "imap", "path": path,
                  "connection": {"id": "1", "settings": settings}}
        return lcmd_plugin.Target(self.request, params)

    def list(self, path, **settings):
        target = self.target(path, **settings)
        return {entry["name"]: entry for entry in self.plugin.list(target)}

    def name(self, folder, start, **settings):
        found = [n for n in self.list(folder, **settings) if n.startswith(start)]
        self.assertEqual(len(found), 1, found)
        return found[0]

    def read(self, path, **settings):
        return b"".join(self.plugin.read(self.target(path, **settings), 0, None))

    def write(self, path, data, **settings):
        self.plugin.write(self.target(path, **settings), iter([data]))

    def box(self, name):
        return self.server.mailboxes[name].messages

    def sent(self):
        return b"\n".join(self.server.log).upper()

    def fails(self, code, call, *arguments, **settings):
        with self.assertRaises(lcmd_plugin.Error) as raised:
            call(*arguments, **settings)
        self.assertEqual(raised.exception.code, code, raised.exception.message)
        return raised.exception.message


class Places(Server):
    """The file system."""

    def test_folders_and_messages(self):
        self.assertIn("Lists", self.list("/"))
        inbox = sorted(self.list("/INBOX"))
        self.assertEqual(len(inbox), 3, inbox)
        self.assertRegex(inbox[1], r"^2026-01-05 10\.00 Ann - First \[[0-9a-f]{10}\]\.eml$")
        self.assertEqual(inbox[2], "Entwürfe")
        self.assertEqual(sorted(self.list("/Lists")), ["50%25 off%2Eeml"])
        self.assertEqual(self.list("/Lists/50%25 off%2Eeml"), {})
        self.assertEqual(len(self.list("/INBOX/Entwürfe")), 1)
        self.fails("not_found", self.list, "/Nothing")

    def test_a_big_folder_is_listed_in_pieces(self):
        entries = self.plugin.list(self.target("/Big"))
        next(entries)
        self.assertEqual(self.sent().count(b" FETCH 1:200 "), 1)
        self.assertNotIn(b" FETCH 201:", self.sent())
        self.assertEqual(sum(1 for _ in entries), 999)
        self.assertEqual(self.sent().count(b" FETCH 801:1000 "), 1)

    def test_cancelling_keeps_the_connection(self):
        entries = self.plugin.list(self.target("/Big"))
        next(entries)
        self.request.cancelled = True
        with self.assertRaises(lcmd_plugin.Cancelled):
            list(entries)
        self.assertIsNotNone(self.plugin.sessions["1"].connection)

    def test_reading_changes_nothing(self):
        path = "/INBOX/" + self.name("/INBOX", "0000-00-00 00.00 Józef")
        self.assertEqual(
            self.plugin.stat(self.target(path))["size"], len(fake_imap.with_attachment())
        )
        data = self.read(path)
        self.assertEqual(data, fake_imap.with_attachment())
        for forbidden in (b" SELECT ", b" STORE ", b" BODY[", b"RFC822)"):
            self.assertNotIn(forbidden, self.sent())
        # Only a name that fits completely finds a message.
        self.fails("not_found", self.plugin.stat, self.target(path.replace("zef", "sef")))

    def test_the_connection_is_kept_and_made_again(self):
        self.list("/")
        self.list("/INBOX")
        self.assertEqual(self.request.asked, [False])
        self.plugin.sessions["1"].connection.sock.shutdown(socket.SHUT_RDWR)
        self.assertIn("INBOX", self.list("/"))
        self.assertEqual(self.request.asked, [False, False])

    def test_a_wrong_password_is_asked_for_again(self):
        self.request.passwords = ["wrong", "line\r\nbreak", fake_imap.PASSWORD]
        self.assertIn("INBOX", self.list("/"))
        self.assertEqual(self.request.asked, [False, True, True])
        self.assertNotIn(b"BREAK", self.sent())

    def test_login_without_auth_plain(self):
        self.server.plain = False
        self.server.password = 'a "b" \\c'
        self.request.passwords = ['a "b" \\c']
        self.assertIn("INBOX", self.list("/"))
        self.plugin.sessions["1"].close()
        self.request.passwords = ["ź"]
        message = self.fails("io", self.list, "/")
        self.assertNotIn("ź", message)

    def test_errors_of_the_server(self):
        self.fails("unavailable", self.list, "/", port=1)
        self.fails("invalid_params", self.list, "/", user="a\r\nb LOGOUT")

    def test_a_message_is_stored_byte_for_byte_with_its_flags_and_date(self):
        data = b"Subject: odd\r\nMessage-ID: <o@x>\r\n\r\n\xff\xfe\r\nbare\nline\r\n" + b"x" * 100_000
        source = self.box(b"INBOX")
        source.append([9, data, {"\\Seen", "\\Flagged"}, "01-Feb-2020 08:00:00 +0300"])
        name = self.name("/INBOX", "0000-00-00 00.00 (no sender) - odd")
        read = self.read("/INBOX/" + name)
        self.assertEqual(read, data)
        self.write("/Big/" + name, read)
        stored = self.box(b"Big")[-1]
        self.assertEqual(stored[1:], [data, {"\\Seen", "\\Flagged"}, "01-Feb-2020 08:00:00 +0300"])
        # Found under its name, and never replaced.
        self.assertEqual(self.plugin.stat(self.target("/Big/" + name))["name"], name)
        self.fails("already_exists", self.write, "/Big/" + name, read)
        self.assertIn(name, self.list("/Big"))

    def test_a_local_file(self):
        data = b"Subject: local\nDate: Mon, 05 Jan 2026 10:00:00 +0200\n\nbare\n"
        self.write("/INBOX/note.eml", data)
        stored = self.box(b"INBOX")[-1]
        self.assertEqual(stored[1], data.replace(b"\n", b"\r\n"))
        self.assertEqual(stored[2:], [{"\\Seen"}, "05-Jan-2026 10:00:00 +0200"])
        # Under the name lcmd wrote, while listed under its own.
        self.assertEqual(self.plugin.stat(self.target("/INBOX/note.eml"))["name"], "note.eml")
        self.assertNotIn("note.eml", self.list("/INBOX"))
        self.assertEqual(self.read("/INBOX/note.eml"), stored[1])
        self.fails("already_exists", self.write, "/INBOX/note.eml", data)
        self.fails("invalid_data", self.write, "/INBOX/x", b"just some text\n")
        self.fails("unsupported", self.write, "/x.eml", data)
        self.fails("unsupported", self.write, "/Lists/x.eml", data)

    def test_equal_messages_are_numbered(self):
        self.write("/INBOX/a.eml", NEW)
        name = self.name("/INBOX", "0000-00-00 00.00 me@example.org - new")
        second = name.replace(".eml", " (2).eml")
        # The second of two, copied first, keeps its name.
        self.write("/Big/" + second, NEW)
        self.write("/Big/" + name, NEW)
        self.assertLessEqual({name, second}, set(self.list("/Big")))

    def test_the_second_of_two_keeps_its_name_when_the_first_is_deleted(self):
        source = self.box(b"INBOX/Entw&APw-rfe")
        source.clear()
        source.extend([uid, NEW, set(), fake_imap.DATE] for uid in (1, 2))
        first, second = sorted(self.list("/INBOX/Entwürfe"), key=len)
        self.plugin.remove(self.target("/INBOX/Entwürfe/" + first), False)
        self.plugin.remove(self.target("/INBOX/Entwürfe/" + second), False)
        self.assertEqual([m[2] for m in source], [{"\\Deleted"}] * 2)

    def test_a_folder_without_the_right_to_add(self):
        self.server.mailboxes[b"Big"].rights = "lr"
        self.assertIn("may not add", self.fails("permission_denied", self.write, "/Big/a.eml", NEW))
        self.assertNotIn(b"APPEND", self.sent())

    def test_uid_copy_within_a_mailbox(self):
        self.box(b"INBOX")[0][2].add("\\Flagged")
        name = self.name("/INBOX", FIRST[:0] + "2026-01-05 10.00 Ann")
        self.plugin.copy(self.target("/INBOX/" + name), "/Big/" + name)
        self.assertIn(b"UID COPY 3", self.sent())
        self.assertNotIn(b"APPEND", self.sent())
        self.assertEqual(self.box(b"Big")[-1][2], {"\\Flagged"})
        self.fails("already_exists", self.plugin.copy, self.target("/INBOX/" + name), "/Big/" + name)

    def test_folders_are_made(self):
        for path in ("/Neu ü", "/INBOX/sub", "/Lists/x.eml"):
            self.plugin.create_folder(self.target(path))
            self.assertTrue(self.plugin.stat(self.target(path))["folder"])
        self.assertIn(b"Neu &APw-", self.server.mailboxes)
        self.assertIn(b"INBOX/sub", self.server.mailboxes)
        self.assertIn(b"Lists/x.eml", self.server.mailboxes)
        self.write("/Lists/x.eml/m.eml", NEW)
        self.fails("already_exists", self.plugin.create_folder, self.target("/INBOX/sub"))
        self.fails("invalid_params", self.plugin.create_folder, self.target("/a%2Fb"))

    def test_quota_and_lost_connections(self):
        self.assertIn("full", self.fails("no_space", self.write, "/Full/a.eml", NEW))
        # Stored, but the answer never came: found, so reported as done.
        self.write("/Stored-then-lost/a.eml", NEW)
        self.assertEqual(len(self.box(b"Stored-then-lost")), 1)
        self.assertEqual(self.sent().count(b"APPEND"), 2)
        self.fails("unavailable", self.write, "/Lost/a.eml", NEW)
        self.assertEqual(self.box(b"Lost"), [])

    def test_a_cancelled_message_that_arrived_is_not_stored_twice(self):
        def cancel():
            while b"APPEND" not in self.sent():
                time.sleep(0.05)
            self.request.cancelled = True

        thread = threading.Thread(target=cancel)
        thread.start()
        with self.assertRaises(lcmd_plugin.Cancelled):
            self.write("/Slow/note.eml", NEW)
        thread.join()
        # The server goes on storing it.
        deadline = time.monotonic() + 30
        while not self.box(b"Slow"):
            self.assertLess(time.monotonic(), deadline)
            time.sleep(0.05)
        self.request.cancelled = False
        self.assertEqual(self.plugin.stat(self.target("/Slow/note.eml"))["name"], "note.eml")
        self.fails("already_exists", self.write, "/Slow/note.eml", NEW)
        self.assertEqual(len(self.box(b"Slow")), 1)

    def test_deleting_sets_the_flag_and_nothing_more(self):
        for unselect in (True, False):
            self.server.unselect = unselect
            box = "/INBOX" if unselect else "/Big"
            name = sorted(self.list(box))[0]
            count = len(self.box(box[1:].encode()))
            self.plugin.sessions["1"].close()
            self.plugin.remove(self.target(f"{box}/{name}"), False)
            self.assertEqual(len(self.box(box[1:].encode())), count)
            self.assertEqual(
                sum("\\Deleted" in m[2] for m in self.box(box[1:].encode())), 1
            )
            self.assertNotIn(name, self.list(box))
            self.fails("not_found", self.plugin.stat, self.target(f"{box}/{name}"))
            self.plugin.sessions["1"].close()
        self.assertIn(b" UNSELECT", self.sent())

    def test_deleted_messages_can_be_shown_and_a_new_copy_stored(self):
        self.write("/Big/a.eml", NEW)
        name = self.name("/Big", "0000-00-00 00.00 me@example.org - new")
        self.plugin.remove(self.target("/Big/" + name), False)
        self.write("/Big/" + name, NEW)
        self.assertEqual(len([m for m in self.box(b"Big") if m[1] == NEW]), 2)
        shown = self.list("/Big", show_deleted=True)
        marked = name.replace(".eml", " (deleted).eml")
        self.assertIn(marked, shown)
        self.assertIn(name, shown)
        self.assertEqual(self.read("/Big/" + marked, show_deleted=True), NEW)
        self.fails(
            "unsupported", self.plugin.remove, self.target("/Big/" + marked, show_deleted=True),
            False,
        )
        # Copied out without the flag, never by UID COPY.
        self.fails(
            "unsupported", self.plugin.copy, self.target("/Big/" + marked, show_deleted=True),
            "/INBOX/" + marked,
        )
        self.write("/INBOX/" + marked, NEW, show_deleted=True)
        self.assertNotIn("\\Deleted", self.box(b"INBOX")[-1][2])

    def test_folders_and_read_only_folders_are_not_deleted(self):
        for box, code in (("ReadOnly", "permission_denied"), ("Kept", "unsupported")):
            name = next(iter(self.list("/" + box)))
            self.fails(code, self.plugin.remove, self.target(f"/{box}/{name}"), False)
            self.assertEqual(self.box(box.encode())[0][2], set())
            self.assertIn(name, self.list("/" + box))
        message = self.fails("unsupported", self.plugin.remove, self.target("/INBOX"), True)
        self.assertIn("not deleted", message)

    def test_a_changed_uidvalidity(self):
        name = self.name("/INBOX", "2026-01-05 10.00 Ann")
        self.server.mailboxes[b"INBOX"].validity += 1
        self.box(b"INBOX")[0][1] = NEW  # UID 3 is another message now.
        self.fails("not_found", self.plugin.remove, self.target("/INBOX/" + name), False)
        self.assertNotIn(b" STORE ", self.sent())


@unittest.skipUnless(shutil.which("openssl"), "openssl is not installed")
class Tls(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.folder = tempfile.TemporaryDirectory()
        cls.cert, cls.key = (os.path.join(cls.folder.name, n) for n in ("cert", "key"))
        subprocess.run(
            ["openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt",
             "ec_paramgen_curve:prime256v1", "-nodes", "-days", "2", "-subj", "/CN=localhost",
             "-addext", "subjectAltName=DNS:localhost", "-keyout", cls.key, "-out", cls.cert],
            check=True, capture_output=True,
        )

    @classmethod
    def tearDownClass(cls):
        cls.folder.cleanup()

    def test_certificates_are_checked(self):
        for security in ("tls", "starttls"):
            server = fake_imap.Server(self.cert, self.key, security == "starttls")
            try:
                with mock.patch.dict(os.environ), self.subTest(security):
                    os.environ.pop("SSL_CERT_FILE", None)
                    with self.assertRaises(ssl.SSLCertVerificationError):
                        mailbox_fs.imap_link.open_connection("localhost", server.port, security)
                    os.environ["SSL_CERT_FILE"] = self.cert
                    connection = mailbox_fs.imap_link.open_connection("localhost", server.port, security)
                    self.assertTrue(mailbox_fs.imap_link.log_in(
                        connection, fake_imap.USER, fake_imap.PASSWORD))
                    connection.shutdown()
                    # The name must fit too.
                    with self.assertRaises(ssl.SSLCertVerificationError):
                        mailbox_fs.imap_link.open_connection("127.0.0.1", server.port, security)
                    # No password goes out before TLS.
                    sent = [line.split()[1] for line in server.log]
                    self.assertEqual(sent.count(b"AUTHENTICATE"), 1, sent)
            finally:
                server.shutdown()
                server.server_close()

    def test_starttls_is_never_left_out(self):
        server = fake_imap.Server()
        try:
            with self.assertRaises(imaplib.IMAP4.error):
                mailbox_fs.imap_link.open_connection("localhost", server.port, "starttls")
        finally:
            server.shutdown()
            server.server_close()


def command(request, path, server):
    """"Search on the server" started in `path` of the mailbox."""
    settings = {"host": "127.0.0.1", "port": server.port, "user": fake_imap.USER}
    folder = {"name": "x", "place": {"scheme": "imap", "connection": "1", "path": path,
                                     "settings": settings}}
    params = {"command": "search", "folder": folder, "other_folder": {"name": "y"},
              "items": [], "language": "en"}
    return lcmd_plugin.Command(request, params)


class Searching(Server):
    """The command and the folders of what it found."""

    def search(self, path="/INBOX", **filled):
        self.request.filled = [dict({"text": "Hello", "in": "folder"}, **filled)]
        return search.command(self.plugin, command(self.request, path, self.server))

    def found(self, result):
        return result["open"]["place"]["path"]

    def test_what_is_found_is_a_folder_that_survives_a_restart(self):
        result = self.search()
        self.assertEqual(result["message"], "Messages found: 1")
        path = self.found(result)
        self.assertEqual(path, "/INBOX/%search text=Hello&since=&in=folder")
        self.assertEqual(self.request.of, ["folder"])
        (name,) = self.list(path)
        self.assertRegex(name, r"^2026-01-05 10\.00 Ann - First ")
        data = self.read(path + "/" + name)
        self.assertEqual(data, self.box(b"INBOX")[0][1])
        # A new process knows nothing but the name of the folder.
        self.plugin.sessions["1"].close()
        self.plugin = mailbox_fs.Mailbox()
        self.assertEqual(self.plugin.stat(self.target(path + "/" + name))["name"], name)
        self.assertEqual(self.read(path + "/" + name), data)
        self.assertTrue(self.plugin.stat(self.target(path))["folder"])
        self.fails("not_found", self.read, path + "/other.eml")

    def test_all_folders_and_a_date(self):
        path = self.found(self.search("/", text="@example.org", **{"in": "all"}))
        found = self.list(path)
        self.assertEqual(len(found), search.MAX_FOUND)
        path = self.found(self.search("/INBOX", text="example.org", **{"in": "all"}))
        self.assertEqual(len(self.list(path)), 3)
        result = self.search(since="2026-01-06")
        self.assertEqual(result, {"message": "No messages found."})
        self.assertIn(b"SINCE 6-JAN-2026", self.sent())
        self.assertIn("since=2026-01-05", self.found(self.search(since="2026-01-05")))
        # From a result, the folder it was found in is searched.
        again = self.search(path + "/", text="Draft", **{"in": "all"})
        self.assertEqual(self.found(again), "/INBOX/%search text=Draft&since=&in=all")

    def test_text_goes_as_a_literal_and_never_as_a_command(self):
        for text in ('" ALL', "x {3}", ") UID STORE 1 +FLAGS (\\Deleted", "a/b&in=all%", "Józef"):
            self.server.literals.clear()
            self.search(text=text)
            self.assertEqual(self.server.literals, [text.encode()], text)
        self.assertIn(b"CHARSET UTF-8", self.sent())
        self.assertNotIn(b" STORE ", self.sent().replace(b"UID STORE 1 +FLAGS (\\DELETED", b""))
        # The same from a name anyone could type.
        self.server.literals.clear()
        self.list("/INBOX/%search text=a%0D%0Ab&since=&in=folder")
        self.assertEqual(self.server.literals, [b"a\r\nb"])
        for name in ("%search text=a%00&since=&in=folder", "%search text=a&since=2026&in=folder",
                     "%search text=a&since=&in=other", "%search text=%FF&since=&in=folder"):
            self.fails("not_found", self.list, "/INBOX/" + name)

    def test_the_results_are_only_read(self):
        path = self.found(self.search())
        (name,) = self.list(path)
        inner = path + "/" + name
        entries = self.plugin.list(self.target(path))
        limit = []

        def listed():
            limit.append((yield from entries))

        list(listed())
        self.assertEqual(limit, [[]])
        self.fails("unsupported", self.write, path + "/new.eml", NEW)
        for call in (
            lambda: self.plugin.remove(self.target(inner), False),
            lambda: self.plugin.create_folder(self.target(path + "/new")),
            lambda: self.plugin.create_folder(self.target("/INBOX/%search text=a&since=&in=all")),
            lambda: self.plugin.copy(self.target(inner), "/Lists/copy.eml"),
            lambda: self.plugin.copy(self.target("/INBOX"), path + "/copy.eml"),
        ):
            self.fails("unsupported", call)
        self.assertNotIn(b" STORE ", self.sent())

    def test_suggestions_errors_and_what_cannot_be(self):
        self.list("/INBOX")
        self.search()
        text = self.request.forms[0][0][0]
        self.assertIn("Ann", text["suggest"])
        self.request.filled = [{"text": "ż" * 300, "in": "folder"}, None]
        self.fails("cancelled", search.command, self.plugin,
                   command(self.request, "/INBOX", self.server))
        self.assertEqual(self.request.forms[-1][1], {"text": "This is too long."})
        choices = [choice["value"] for choice in search.form_fields(
            self.plugin.sessions["1"], True)[1]["choices"]]
        self.assertEqual(choices, ["all"])
        self.request.features = ()
        self.fails("unsupported", search.command, self.plugin,
                   command(self.request, "/INBOX", self.server))
        self.request.features = ("forms",)
        other = command(self.request, "/", self.server)
        other.folder = {"name": "home", "path": "/home"}
        self.fails("unsupported", search.command, self.plugin, other)


class Settings(Server):
    """The settings page of the plugin."""

    def test_names_of_the_subject_alone(self):
        self.request.settings = {"names": "subject"}
        found = [name for name in self.list("/INBOX") if name.startswith("First [")]
        self.assertEqual(len(found), 1)
        self.assertEqual(self.read("/INBOX/" + found[0]), self.box(b"INBOX")[0][1])
        self.write("/INBOX/a.eml", NEW)
        self.assertEqual(len([n for n in self.list("/INBOX") if n.startswith("new [")]), 1)

    def test_the_largest_message(self):
        self.request.settings = {"max_message_mib": 1}
        large = b"Subject: large\r\n\r\n" + b"x" * (1024 * 1024)
        self.box(b"INBOX").append([90, large, set(), fake_imap.DATE])
        name = self.name("/INBOX", "0000-00-00 00.00 (no sender) - large")
        self.fails("unsupported", self.read, "/INBOX/" + name)
        self.fails("no_space", self.write, "/Big/a.eml", large)


class Certificates(unittest.TestCase):
    """A certificate the system does not trust, with TLS as a user meets it."""

    @classmethod
    def setUpClass(cls):
        cls.folder = tempfile.mkdtemp()
        cls.certificates = []
        for number in ("1", "2"):
            cert, key = (os.path.join(cls.folder, number + ending) for ending in (".crt", ".key"))
            command_line = ["openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt",
                            "ec_paramgen_curve:prime256v1", "-nodes", "-days", "2", "-subj",
                            "/CN=localhost", "-keyout", key, "-out", cert]
            try:
                subprocess.run(command_line, check=True, capture_output=True)
            except (OSError, subprocess.CalledProcessError):
                raise unittest.SkipTest("openssl is not installed") from None
            cls.certificates.append((cert, key))

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.folder)

    def start(self, starttls=False, *answers):
        self.server = fake_imap.Server(*self.certificates[0], starttls=starttls)
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        self.plugin = mailbox_fs.Mailbox()
        self.addCleanup(self.close)
        self.request = Request(fake_imap.PASSWORD)
        self.request.server = self.server
        self.request.answers = list(answers)
        self.security = "starttls" if starttls else "tls"

    def close(self):
        for session in self.plugin.sessions.values():
            session.close()

    def list(self):
        settings = {"host": "127.0.0.1", "port": self.server.port,
                    "security": self.security, "user": fake_imap.USER}
        params = {"scheme": "imap", "path": "/",
                  "connection": {"id": "1", "settings": settings}}
        return list(self.plugin.list(lcmd_plugin.Target(self.request, params)))

    def reconnect(self):
        """As after the server or the network dropped the connection."""
        self.close()
        self.request.server, self.request.asked = None, []

    def fails(self, code):
        with self.assertRaises(lcmd_plugin.Error) as raised:
            self.list()
        self.assertEqual(raised.exception.code, code, raised.exception.message)
        self.assertEqual(self.request.asked, [], "no password")
        self.assertNotIn(b"AUTHENTICATE", b"".join(self.server.log))
        return raised.exception.message

    def test_connect_once(self):
        for starttls in (False, True):
            self.start(starttls, "once")
            self.assertTrue(self.list())
            (key, title, text, choices), = self.request.questions
            self.assertIn("127.0.0.1:%d" % self.server.port, text)
            self.assertRegex(text, r"SHA-256 fingerprint:\n([0-9A-F]{2}:){15}[0-9A-F]{2}\n")
            self.assertIn("not trusted: ", text)
            self.assertNotIn("changed", text)
            self.assertEqual(
                [(c["id"], c.get("remember", False)) for c in choices],
                [("once", False), ("always", True)],
            )
            self.assertLessEqual(len(key), 200)
            # Kept while the program runs: not asked again.
            self.reconnect()
            self.assertTrue(self.list())
            self.assertEqual(len(self.request.questions), 1)

    def test_no_password_without_a_yes(self):
        self.start(False, "cancelled", "question_required", "unsupported")
        self.fails("cancelled")
        self.fails("question_required")
        # When lcmd cannot ask, the certificate is just refused.
        self.assertIn("is not trusted", self.fails("unavailable"))

    def test_a_changed_certificate_asks_again(self):
        self.start(False, "always", "once", "once")
        self.list()
        first = self.request.questions[0]
        self.reconnect()
        self.server.tls = fake_imap.tls_context(*self.certificates[1])
        self.list()
        second = self.request.questions[1]
        self.assertNotEqual(first[0], second[0])
        self.assertIn("changed since you accepted it", second[2])
        # A new process cannot know that it changed, and does not say so.
        self.reconnect()
        self.plugin = mailbox_fs.Mailbox()
        self.list()
        self.assertNotIn("changed", self.request.questions[2][2])

    def test_only_the_accepted_certificate_is_used(self):
        self.start(False)
        with self.assertRaises(lcmd_plugin.Error):
            mailbox_fs.imap_link.open_connection("127.0.0.1", self.server.port, "tls", "0" * 64)
        self.assertNotIn(b"AUTHENTICATE", b"".join(self.server.log))


if __name__ == "__main__":
    unittest.main()
