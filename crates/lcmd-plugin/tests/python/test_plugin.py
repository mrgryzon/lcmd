"""The Python plugin of the host tests; most methods of test_plugin/main.rs, and
the archive types of test_plugin/archives.rs and the file systems of
test_plugin/places.rs, which describe what those do."""

import itertools
import json
import os
import shutil
import stat
import subprocess
import sys
import time

import lcmd_plugin


def act(what):
    if what == "crash":
        print("the archive made me crash", file=sys.stderr, flush=True)
        os._exit(3)
    if what == "hang":
        while True:
            time.sleep(3600)
    if what == "fail":
        raise lcmd_plugin.Error("invalid_data", "the box is broken")


def load(archive, line):
    with archive.open() as file:
        content = json.load(file)
    if "log" in content:
        with open(content["log"], "a", encoding="utf-8") as log:
            log.write("%s\t%s\n" % (line, archive.path or "-"))
    return content


def unlock(archive, content):
    if archive.password() != content["password"]:
        raise archive.wrong_password()


def add(content, change, encrypt):
    next_id = content.get("next", 0)
    content["next"] = next_id + 1
    number = "new %d" % next_id
    text = None
    if "path" in change:
        with open(change["path"], encoding="utf-8", newline="") as file:
            text = file.read()
        if change["name"] == "write":
            content["write"] = text
    content["members"].append(
        lcmd_plugin.member(
            change["name"],
            number,
            None if text is None else len(text.encode("utf-8")),
            folder=change.get("folder"),
            link=change.get("link"),
            modified=change.get("modified"),
            mode=change.get("mode"),
            encrypted=True
            if encrypt and text is not None and content.get("write") != "open"
            else None,
        )
    )
    if text is not None:
        content.setdefault("data", {})[number] = {"text": text}


def apply(content, changes):
    done = 0
    for change in changes:

        def meant(member):
            if "id" in change:
                return member.get("id") == change["id"]
            return "id" not in member and member["name"] == change["name"]

        members = content["members"]
        goes = change["change"] == "delete" or change.get("replace")
        if goes and content.get("write") != "keep":
            content["members"] = [member for member in members if not meant(member)]
        elif change["change"] == "rename":
            for member in filter(meant, members):
                member["name"] = change["to"]
        if change["change"] == "add":
            done += change.get("size", 0)
            add(content, change, changes.encrypt)
            changes.progress(done)


def store(content, changes, fault):
    members = content["members"]
    if fault == "lose":
        del members[0]
    elif fault == "grow":
        members.append(lcmd_plugin.member("more", "more", 0))
    elif fault == "short" and members:
        members[-1]["size"] = 1
    if fault == "nothing":
        return
    if fault == "folder":
        os.mkdir(changes.output)
        return
    text = json.dumps(content)
    with open(changes.output, "x", encoding="utf-8") as file:
        file.write(text[: len(text) // 2])
        file.flush()
        if fault == "cut":
            return
        if fault == "space":
            raise lcmd_plugin.Error("no_space", "the box is full")
        while fault == "slow":
            changes.progress(0)
            time.sleep(0.005)
        act(fault)
        file.write(text[len(text) // 2 :])


def data_of(archive, content, number):
    data = content["data"][number]
    secret = any(
        member.get("id") == number and member.get("encrypted")
        for member in content["members"]
    )
    if secret or data.get("ask"):
        unlock(archive, content)
    for _ in range(data.get("repeat", 1)):
        yield data.get("text", "").encode("utf-8")
    act(data.get("then"))


def convert(error):
    codes = {
        FileNotFoundError: "not_found",
        FileExistsError: "already_exists",
        PermissionError: "permission_denied",
    }
    return lcmd_plugin.Error(codes.get(type(error), "io"), str(error))


def crash():
    print("the place made me crash", file=sys.stderr, flush=True)
    os._exit(3)


class Places(lcmd_plugin.FileSystemPlugin):
    def __init__(self):
        self.logged_in = set()

    def call(self, request, method, params):
        connection = params.get("connection") or {}
        log = connection.get("settings", {}).get("log")
        line = "%s %s\n" % (method[len("filesystem."):], params.get("path", ""))

        def write(sign):
            if log:
                with open(log, "a", encoding="utf-8") as file:
                    file.write(sign + line)

        write("+")
        try:
            return super().call(request, method, params)
        except OSError as error:
            raise convert(error) from error
        finally:
            write("-")

    def at(self, target, path=None):
        root = "own" if target.scheme == "own" else target.settings["root"]
        return os.path.join(root, (path or target.path).lstrip("/"))

    def setting(self, target, key):
        """A setting; `@file` stands for what that file holds (nothing when
        there is none), so a test can change a fault, or keep a password out
        of the settings. Only this plugin does that."""
        value = target.settings.get(key, "")
        if not value.startswith("@"):
            return value
        try:
            with open(value[1:], encoding="utf-8") as file:
                return file.read().strip()
        except OSError:
            return ""

    def fault(self, target, method):
        name, _, what = self.setting(target, "fault").partition(":")
        return what if name == method else ""

    def begin(self, target, method):
        logins = [(None, self.setting(target, "login"))]
        for login in self.setting(target, "logins").split(";"):
            key, _, login = login.partition("=")
            logins.append((key, login))
        password = ""
        for key, login in logins:
            if not login or (target.connection, key) in self.logged_in:
                continue
            wrong = False
            while True:
                password = target.request.password("Log in", wrong, key)
                if password == login:
                    break
                if wrong and method != "connect":
                    raise lcmd_plugin.Error("wrong_password", "refused")
                wrong = True
            self.logged_in.add((target.connection, key))
        certificate = target.settings.get("certificate")
        if certificate:
            target.request.ask(
                "certificate " + certificate,
                "Unknown\x1b[1m certificate",
                "Line 1\nLine 2",
                [
                    {"id": "once", "label": "Trust once"},
                    {"id": "always", "label": "Trust always", "remember": True},
                ],
            )
        what = self.fault(target, method)
        if what == "crash":
            crash()
        if what == "hang":
            while True:
                time.sleep(3600)
        if what == "fail":
            raise lcmd_plugin.Error("io", "it is broken")
        codes = {
            "denied": "permission_denied",
            "exists": "already_exists",
            "missing": "not_found",
            "unsupported": "unsupported",
        }
        if what in codes:
            raise lcmd_plugin.Error(codes[what], "The plugin says why.")
        if what == "lost":
            raise lcmd_plugin.Error("unavailable", "the server is gone")
        if what == "leak":
            print("LOGIN", password, file=sys.stderr, flush=True)
            raise lcmd_plugin.Error("io", "LOGIN %s failed" % password)

    def connect(self, target):
        self.begin(target, "connect")

    def entry(self, path):
        found = os.lstat(path)
        more = {"modified": found.st_mtime, "mode": stat.S_IMODE(found.st_mode)}
        name = os.path.basename(path)
        if stat.S_ISDIR(found.st_mode):
            return lcmd_plugin.entry(name, folder=True, **more)
        if stat.S_ISLNK(found.st_mode):
            return lcmd_plugin.entry(
                name,
                link=os.readlink(path),
                folder=os.path.isdir(path),
                broken=not os.path.exists(path),
                **more
            )
        return lcmd_plugin.entry(name, found.st_size, **more)

    def list(self, target):
        self.begin(target, "list")
        what = self.fault(target, "list")
        if what == "endless":
            for number in itertools.count():
                yield lcmd_plugin.entry("file %d" % number, number)
        while what == "empty":
            target.request.partial({"entries": []})
        folder = self.at(target)
        special = os.path.join(folder, ".entries.json")
        if os.path.exists(special):
            with open(special, encoding="utf-8") as file:
                content = json.load(file)
            yield from content["entries"]
            return ["remove"] if content.get("limit") else None
        names = os.listdir(folder)
        if what == "middle":
            target.request.partial(
                {"entries": [self.entry(os.path.join(folder, name)) for name in names]}
            )
            crash()
        for name in names:
            yield self.entry(os.path.join(folder, name))
        return None

    def stat(self, target):
        self.begin(target, "stat")
        found = self.entry(self.at(target))
        what = self.fault(target, "stat")
        if what == "estimated":
            found.update(size=1, estimated=True)
        if what == "unknown":
            found.pop("size", None)
        return found

    def read(self, target, offset, length):
        self.begin(target, "read")
        what = self.fault(target, "read")
        with open(self.at(target), "rb") as file:
            file.seek(offset)
            data = file.read() if length is None else file.read(length)
        if what in ("short", "middle", "stop"):
            data = data[:3]
        for start in range(0, len(data), 100_000):
            yield data[start : start + 100_000]
        if what == "middle":
            target.request.progress()
            crash()
        while what == "stop":
            time.sleep(3600)
        if what == "long":
            yield b"more"
        if what == "lie":
            target.request.send(b"x")

    def write(self, target, data):
        self.begin(target, "write")
        what = self.fault(target, "write")
        if what == "partial":
            start = next(iter(data))
            with open(self.at(target), "wb") as file:
                file.write(start[:3])
            while True:
                target.request.progress()
                time.sleep(0.01)
        if what == "stored":
            contents = b"".join(data)
            with open(self.at(target), "wb") as file:
                file.write(contents)
            while not target.request.cancelled:
                target.request.progress()
                time.sleep(0.01)
            return
        if what in ("middle", "short"):
            next(iter(data))
            if what == "middle":
                crash()
            data.received = 3
            return
        # Complete before the old file goes: atomic_write.
        contents = b"".join(data)
        if data.size is not None and data.size != len(contents):
            raise lcmd_plugin.Error("invalid_params", "a wrong size")
        path = self.at(target)
        mode = "xb" if data.new else "r+b" if data.offset is not None else "wb"
        with open(path, mode) as file:
            file.truncate(data.offset or 0)
            file.seek(data.offset or 0)
            file.write(contents)

    def create_folder(self, target):
        self.begin(target, "create_folder")
        os.mkdir(self.at(target))

    def remove(self, target, folder):
        self.begin(target, "remove")
        (os.rmdir if folder else os.remove)(self.at(target))

    def rename(self, target, to):
        self.begin(target, "rename")
        os.replace(self.at(target), self.at(target, to))

    def copy(self, target, to):
        self.begin(target, "copy")
        shutil.copyfile(self.at(target), self.at(target, to))

    def set(self, target, modified, mode):
        self.begin(target, "set")
        if modified is not None:
            os.utime(self.at(target), (modified, modified))
        if mode is not None:
            os.chmod(self.at(target), mode)

    def space(self, target):
        self.begin(target, "space")
        return 1000, 5000


class Facts(lcmd_plugin.MetadataPlugin):
    def read(self, file, fields):
        with file.open() as data:
            line = data.readline(64).decode("utf-8", "replace").rstrip("\n")
        values = {"text": line, "number": file.size, "flag": True, "size": 2048}
        values.update(date=86400.5, duration=75, none=None)
        return {name: values[name] for name in fields if name in values}


class Test(lcmd_plugin.ArchivePlugin):
    id = "test.python"
    version = "1.0"
    provides = ["metadata", "archive", "filesystem"]
    places = Places()
    hello = None

    def start(self, hello):
        self.hello = hello

    def command(self, request, params):
        """`command.run` of the form tests: asks lcmd for what `steps` say and
        returns what came back; `leak` then puts the secret it got into the
        texts lcmd shows."""
        answers = []
        for step in params["steps"]:
            for _ in range(step.get("times", 1)):
                try:
                    answers.append(request._ask(step["method"], step["params"], []))
                except lcmd_plugin.Error as error:
                    answers.append({"error": error.code, "message": error.message})
        if "leak" in params:
            secret = answers[0]["values"][params["leak"]]
            print("got", secret, file=sys.stderr, flush=True)
            request.progress(message="using " + secret)
            raise lcmd_plugin.Error("io", "refused " + secret)
        return answers

    def check(self, archive, head, tail):
        content = load(archive, "check")
        act(content.get("check"))
        return (
            content.get("check") is not False
            and head.startswith(b"{")
            and tail.endswith(b"}")
        )

    def list(self, archive, folder):
        content = load(archive, "list " + (folder or ""))
        if content.get("secret_names"):
            unlock(archive, content)
        what = content.get("list")
        if what == "endless":
            for number in itertools.count():
                yield lcmd_plugin.member("file %d" % number, number, 1)
        while what == "empty":
            archive.request.partial({"members": []})
        yield from content["members"] if folder is None else content["folders"][folder]
        act(what)

    def read(self, archive, member):
        content = load(archive, "read " + member)
        yield from data_of(archive, content, member)

    def write(self, archive, changes):
        content = {"box": 1, "members": []}
        if archive:
            content = load(archive, "write")
        apply(content, changes)
        fault = content.get("write")
        if changes.encrypt and fault != "silent":
            password = changes.password()
            if content.get("password", password) != password:
                raise lcmd_plugin.Error("wrong_password", "wrong password")
            content["password"] = password
        if changes.level is not None:
            content["level"] = changes.level
        store(content, changes, fault)

    def extract(self, archive, members):
        content = load(archive, "extract")
        for part in content.get("parts", ()):
            if isinstance(part, str):
                archive.request.send(part.encode("utf-8"))
            else:
                archive.request.partial(part)
        if "parts" in content:
            return
        for member in content["members"]:
            if member.get("size"):
                number = member["id"]
                yield number, data_of(archive, content, number)

    def call(self, request, method, params):
        params = params or {}
        if method == "test.pid":
            return os.getpid()
        if method == "test.hello":
            return self.hello
        if method in ("test.params", "params"):
            return params
        if method == "command.run":
            return self.command(request, params)
        if method == "test.ask":
            # As `command.run`, but of another request.
            return self.command(request, params)
        if method == "test.crash":
            print("\x1b[31mabout to crash\x1b[0m", file=sys.stderr, flush=True)
            os._exit(3)
        if method == "test.wait":
            while True:
                request.check_cancelled()
                time.sleep(0.001)
        if method == "test.list":
            for index in range(params["count"]):
                request.partial([index, "x" * 1000])
            return None
        if method == "test.upload":
            size = total = 0
            while True:
                chunk = request.receive()
                if not chunk:
                    return {"size": size, "sum": total}
                size += len(chunk)
                total += sum(chunk)
        if method == "test.password":
            wrong = False
            while request.password("For\x1b[1m the test", wrong) != "zażółć":
                wrong = True
            return "opened"
        if method == "test.read":
            data = request.read(params["source"]["id"], params["offset"], params["length"])
            request.send(data)
            return len(data)
        if method == "test.fail":
            raise lcmd_plugin.Error("not_found", "no\x07 such\nthing")
        if method == "test.print":
            # Must not reach the protocol, whatever way it is written.
            print("Hello from a print statement")
            os.write(1, b"Hello from the descriptor\n")
            subprocess.run([sys.executable, "-c", "print('Hello from a child')"], check=True)
            return "printed"
        if method == "test.bug":
            return params["missing"]
        if method == "test.child":
            # Outlives the plugin and does not care about its streams.
            child = subprocess.Popen(
                [sys.executable, "-c", "import time; time.sleep(3600)"]
            )
            if params.get("crash"):
                print("child", child.pid, file=sys.stderr, flush=True)
                os._exit(4)
            return child.pid
        if method.startswith("metadata."):
            return Facts().call(request, method, params)
        if method.startswith("filesystem."):
            return self.places.call(request, method, params)
        return super().call(request, method, params)


lcmd_plugin.serve(Test())
