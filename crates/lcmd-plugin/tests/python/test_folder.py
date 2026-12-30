"""Unit tests of the sample "Folder places" (plugins/examples/folder-python): what a
request may reach and change. The test `tests/folder.rs` copies the plugin next to
this file and runs it."""

import os
import shutil
import tempfile
import unittest

import lcmd_plugin

import folder

# What changes something, with its further parameters.
CHANGES = {
    "write": {},
    "create_folder": {},
    "remove": {},
    "rename": {"to": "/other"},
    "copy": {"to": "/other"},
    "set": {"modified": 0, "mode": 0o777},
}


class Request:
    """What the helper gives a request, without lcmd."""

    def __init__(self, data=b""):
        self.data = [data] if data else []
        self.sent = bytearray()
        self.entries = []

    def check_cancelled(self):
        pass

    def receive(self):
        return self.data.pop(0) if self.data else b""

    def send(self, data):
        self.sent += data

    def partial(self, result):
        self.entries += result["entries"]


def snapshot(top):
    """Everything under `top`: names, kinds, contents, modes and times of files."""
    found = {}
    for path, folders, files in os.walk(top):
        for name in folders + files:
            full = os.path.join(path, name)
            made = os.lstat(full)
            content = None
            if os.path.islink(full):
                content = os.readlink(full)
            elif os.path.isfile(full):
                with open(full, "rb") as file:
                    content = (file.read(), made.st_mtime_ns, made.st_mode)
            found[os.path.relpath(full, top)] = content
    return found


class Base(unittest.TestCase):
    def setUp(self):
        self.top = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.top)
        # The folder of the place, and one next to it that must stay as it is.
        self.root = os.path.join(self.top, "root")
        self.outside = os.path.join(self.top, "outside")
        os.makedirs(os.path.join(self.root, "sub"))
        os.makedirs(os.path.join(self.outside, "deep"))
        self.make(self.root, "a.txt", "Hello")
        self.make(self.outside, "secret.txt", "secret")
        self.plugin = folder.Folder()
        self.settings = {"folder": self.root, "read_only": False}

    def make(self, top, name, text):
        with open(os.path.join(top, name), "w", encoding="utf-8") as file:
            file.write(text)

    def text(self, *names):
        with open(os.path.join(self.root, *names), encoding="utf-8") as file:
            return file.read()

    def call(self, method, path, data=b"", **params):
        request = Request(data)
        params = dict(params, scheme="folder", path=path,
                      connection={"id": "1", "settings": self.settings})
        result = self.plugin.call(request, "filesystem." + method, params)
        return request, result

    def fails(self, code, method, path, data=b"x", **params):
        with self.assertRaises(lcmd_plugin.Error) as raised:
            self.call(method, path, data, **params)
        self.assertEqual(raised.exception.code, code, raised.exception.message)
        return raised.exception.message

    def names(self, path="/"):
        return sorted(entry["name"] for entry in self.call("list", path)[0].entries)


class Changing(Base):
    def test_files_are_written_replaced_and_appended_to(self):
        self.assertEqual(self.call("write", "/new", b"abc", new=True)[1], {"length": 3})
        self.fails("already_exists", "write", "/new", new=True)
        self.assertEqual(self.text("new"), "abc")
        os.chmod(os.path.join(self.root, "new"), 0o600)
        self.call("write", "/new", b"12345")
        self.assertEqual(self.text("new"), "12345")
        if os.name != "nt":
            self.assertEqual(os.stat(os.path.join(self.root, "new")).st_mode & 0o777, 0o600)
        self.call("write", "/new", b"-end", offset=2)
        self.assertEqual(self.text("new"), "12-end")
        self.fails("io", "write", "/new", offset=100)
        self.assertEqual(self.text("new"), "12-end")
        self.assertEqual(self.names(), ["a.txt", "new", "sub"])

    def test_a_write_that_stops_leaves_the_old_file(self):
        class Broken(Request):
            def receive(self):
                if self.data:
                    return self.data.pop(0)
                raise lcmd_plugin.Cancelled()

        params = {"scheme": "folder", "path": "/a.txt",
                  "connection": {"id": "1", "settings": self.settings}}
        with self.assertRaises(lcmd_plugin.Cancelled):
            self.plugin.call(Broken(b"part"), "filesystem.write", params)
        self.assertEqual(self.text("a.txt"), "Hello")
        self.assertEqual(self.names(), ["a.txt", "sub"])

    def test_parts_are_read(self):
        request, result = self.call("read", "/a.txt", offset=1, length=3)
        self.assertEqual((bytes(request.sent), result), (b"ell", {"length": 3}))

    def test_folders_and_files_are_made_renamed_copied_and_removed(self):
        self.call("create_folder", "/new")
        self.fails("already_exists", "create_folder", "/new")
        self.call("copy", "/a.txt", to="/new/b.txt")
        self.assertEqual(self.text("new", "b.txt"), "Hello")
        self.call("rename", "/new/b.txt", to="/sub/c.txt")
        self.fails("already_exists", "rename", "/sub/c.txt", to="/a.txt")
        self.fails("io", "remove", "/sub", folder=True)
        self.call("remove", "/sub/c.txt")
        self.call("remove", "/sub", folder=True)
        self.assertEqual(self.names(), ["a.txt", "new"])

    def test_a_second_name_of_the_same_file_is_taken(self):
        for name in ("b.txt", os.path.join("sub", "a.txt")):
            os.link(os.path.join(self.root, "a.txt"), os.path.join(self.root, name))
        for to in ("/b.txt", "/sub/a.txt"):
            self.fails("already_exists", "rename", "/a.txt", to=to)
        self.assertEqual(self.names(), ["a.txt", "b.txt", "sub"])
        # Another spelling of the same name is no other file, but a second name
        # that only differs in case is one.
        self.call("rename", "/a.txt", to="/A.txt")
        if os.path.exists(os.path.join(self.root, "B.TXT")):
            # A disk that ignores case (Windows) has one name for both, so
            # this changes its spelling only.
            self.call("rename", "/b.txt", to="/B.TXT")
            self.assertEqual(self.names(), ["A.txt", "B.TXT", "sub"])
            return
        os.link(os.path.join(self.root, "A.txt"), os.path.join(self.root, "B.TXT"))
        self.fails("already_exists", "rename", "/b.txt", to="/B.TXT")
        self.assertEqual(self.names(), ["A.txt", "B.TXT", "b.txt", "sub"])

    def test_time_mode_and_space(self):
        self.call("set", "/a.txt", modified=1000000.0)
        self.assertEqual(self.call("stat", "/a.txt")[1]["modified"], 1000000.0)
        if os.name != "nt":
            self.call("set", "/a.txt", mode=0o4750)
            # Only the permission bits: no set-user-id and the like.
            self.assertEqual(self.call("stat", "/a.txt")[1]["mode"], 0o750)
        space = self.call("space", "/")[1]
        self.assertTrue(0 < space["available"] <= space["total"])


class ReadOnly(Base):
    def test_every_change_is_refused_until_the_box_is_unticked(self):
        before = snapshot(self.top)
        # Also a connection made before the box existed.
        for settings in ({"folder": self.root},
                         {"folder": self.root, "read_only": True}):
            self.settings = settings
            for method, params in CHANGES.items():
                message = self.fails("permission_denied", method, "/a.txt", **params)
                self.assertIn("Read only", message)
            self.assertEqual(self.names(), ["a.txt", "sub"])
            self.assertEqual(bytes(self.call("read", "/a.txt")[0].sent), b"Hello")
        self.assertEqual(snapshot(self.top), before)


class Inside(Base):
    """Nothing outside the folder is read or changed."""

    def refuses(self, path, to=None):
        """Every request about `path`, or that would put something at `to`, fails."""
        before = snapshot(self.top)
        methods = dict(CHANGES, stat={}, read={}, list={}, space={})
        for method, params in methods.items():
            if "to" in params and to:
                params = {"to": to}
                path_given = "/a.txt"
            elif to:
                continue
            else:
                path_given = path
            with self.assertRaises(lcmd_plugin.Error, msg=(method, path_given, params)):
                self.call(method, path_given, b"x", **params)
        self.assertEqual(snapshot(self.top), before)

    def test_dots(self):
        for path in ("/..", "/../outside", "/../outside/secret.txt",
                     "/sub/../../outside/secret.txt", "/./a.txt", "/sub/.."):
            self.refuses(path)
        self.refuses(None, to="/../outside/new")
        self.refuses(None, to="/sub/../../outside/secret.txt")

    def test_the_folder_itself(self):
        before = snapshot(self.top)
        for method, params in CHANGES.items():
            with self.assertRaises(lcmd_plugin.Error, msg=method):
                self.call(method, "/", b"x", **params)
        self.assertRaises(lcmd_plugin.Error, self.call, "rename", "/a.txt", to="/")
        self.assertRaises(lcmd_plugin.Error, self.call, "copy", "/a.txt", to="/")
        self.assertEqual(snapshot(self.top), before)

    def test_a_folder_that_is_not_named_as_a_whole(self):
        for given in ("", "root", os.path.join("..", "outside")):
            self.settings = {"folder": given, "read_only": False}
            self.assertRaises(lcmd_plugin.Error, self.call, "list", "/")
            self.assertRaises(lcmd_plugin.Error, self.call, "write", "/new", b"x")

    @unittest.skipIf(os.name == "nt", "links need a privilege on Windows")
    def test_links_that_lead_out(self):
        os.symlink(self.outside, os.path.join(self.root, "out"))
        os.symlink("../outside/secret.txt", os.path.join(self.root, "secret"))
        os.symlink(os.path.join(self.top, "missing"), os.path.join(self.root, "dangling"))
        # Links are left out of listings, and no request goes through or to one.
        self.assertEqual(self.names(), ["a.txt", "sub"])
        for path in ("/out", "/out/secret.txt", "/out/new", "/out/deep", "/secret",
                     "/dangling"):
            before = snapshot(self.top)
            for method, params in dict(CHANGES, stat={}, read={}, list={}, space={}).items():
                with self.assertRaises(lcmd_plugin.Error, msg=(method, path)):
                    self.call(method, path, b"x", **params)
            self.assertEqual(snapshot(self.top), before)
        for to in ("/out/new", "/secret", "/dangling"):
            self.refuses(None, to=to)

    @unittest.skipIf(os.name == "nt", "modes are not set on Windows")
    def test_a_file_that_also_has_a_name_elsewhere(self):
        secret = os.path.join(self.outside, "secret.txt")
        os.link(secret, os.path.join(self.root, "hard"))
        before = snapshot(self.outside)
        self.fails("permission_denied", "set", "/hard", mode=0o777)
        self.fails("permission_denied", "set", "/hard", modified=0)
        # Writing makes a new file here and leaves the other one.
        self.call("write", "/hard", b"changed")
        self.assertEqual(snapshot(self.outside), before)

    @unittest.skipIf(os.name == "nt", "there are no named pipes there")
    def test_special_files(self):
        os.mkfifo(os.path.join(self.root, "pipe"))
        self.assertEqual(self.names(), ["a.txt", "sub"])
        for method, params in dict(CHANGES, stat={}, read={}).items():
            with self.assertRaises(lcmd_plugin.Error, msg=method):
                self.call(method, "/pipe", b"x", **params)


if __name__ == "__main__":
    unittest.main()
