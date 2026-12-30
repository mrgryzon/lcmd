"""An example of a file system plugin: a folder of this computer as a place of
its own. It lists, reads and, unless the place is read only, changes files. See
docs/PLUGINS.md.

Nothing outside the chosen folder is read or changed: paths are taken one name at
a time, and no link is followed. Links and special files are left out. This does
not hold against another program that swaps a folder for a link while a request
runs; a plugin for folders that others write to would have to open one level
after the other."""

import errno
import os
import shutil
import stat
import uuid

import lcmd_plugin

CODES = {
    FileNotFoundError: "not_found",
    FileExistsError: "already_exists",
    PermissionError: "permission_denied",
}
CHANGES = ("write", "create_folder", "remove", "rename", "copy", "set")
# Not to follow a link, nor to wait for a pipe, where the system can say so.
OPEN = os.O_RDONLY
for flag in ("O_NOFOLLOW", "O_NONBLOCK", "O_BINARY"):
    OPEN |= getattr(os, flag, 0)
BLOCK = 65536
# Windows: a junction, or another entry that stands for another place.
STANDS_FOR_ANOTHER = 0x20000000
DEVICES = {"CON", "PRN", "AUX", "NUL"} | {
    kind + number for kind in ("COM", "LPT") for number in "123456789¹²³"
}


def refused(message="Nothing outside the folder is available."):
    return lcmd_plugin.Error("permission_denied", message)


def failed(error):
    code = "no_space" if error.errno == errno.ENOSPC else CODES.get(type(error), "io")
    return lcmd_plugin.Error(code, error.strerror or str(error))


def plain_name(name):
    """Whether `name` can only mean an entry of the folder it is looked up in."""
    if name in ("", ".", "..") or "\0" in name or os.sep in name:
        return False
    if os.name != "nt":
        return True
    # Windows also reads other separators, drives, streams and devices into names,
    # and drops dots and spaces at their end.
    device = name.split(".")[0].rstrip().upper()
    return not (set(name) & set('/\\:') or name[-1] in ". " or device in DEVICES)


def found_at(path):
    """What is at `path` itself, or None."""
    try:
        return os.lstat(path)
    except FileNotFoundError:
        return None


def is_folder(found):
    reparse = getattr(found, "st_reparse_tag", 0)
    return stat.S_ISDIR(found.st_mode) and not reparse & STANDS_FOR_ANOTHER


def is_file(found):
    return stat.S_ISREG(found.st_mode)


def path_of(target, path=None):
    """Where `path` (the one of the request unless given) is on this computer.
    Every folder on the way is a real one; the last name may not exist."""
    root = target.settings.get("folder", "")
    if not os.path.isabs(root):
        raise lcmd_plugin.Error("not_found", "Give the whole path of the folder.", "folder")
    # The chosen folder itself may be reached through links.
    full = os.path.realpath(root)
    names = [name for name in (target.path if path is None else path).split("/") if name]
    if not all(plain_name(name) for name in names):
        raise refused()
    for number, name in enumerate(names):
        full = os.path.join(full, name)
        found = found_at(full)
        if number < len(names) - 1 and not (found and is_folder(found)):
            raise lcmd_plugin.Error("not_found", "There is no such folder.")
    return full


def existing(path):
    """The file or folder at `path`; links and special files do not count."""
    found = found_at(path)
    if found is None or not (is_file(found) or is_folder(found)):
        raise lcmd_plugin.Error("not_found", "There is no such file or folder.")
    return found


def open_file(path):
    if not is_file(existing(path)):
        raise lcmd_plugin.Error("io", "This is not a file.")
    file = os.fdopen(os.open(path, OPEN), "rb")
    # Again, of what was opened: it may have been swapped since.
    if not is_file(os.fstat(file.fileno())):
        file.close()
        raise lcmd_plugin.Error("io", "This is not a file.")
    return file


def respelled(path, new):
    """Whether `new` is only another spelling of `path`, where case does not count.
    A second name of the same file (a hard link) is not: renaming onto it would
    do nothing and leave both."""
    folder, name = os.path.split(new)
    return (folder == os.path.dirname(path)
            and name.casefold() == os.path.basename(path).casefold()
            and name not in os.listdir(folder))


def free_or_file(path):
    """What is at `path`, a place for a file: None, or the file to replace."""
    found = found_at(path)
    if found is not None and not is_file(found):
        raise lcmd_plugin.Error("already_exists", "The name is taken.")
    return found


def store(path, pieces, new=False, like=None):
    """Writes `pieces` next to `path` and then puts them there in one step, so that
    a file is there as a whole or not at all. `like` gives the mode to keep."""
    part = os.path.join(os.path.dirname(path), ".lcmd-%s.part" % uuid.uuid4().hex)
    try:
        with open(part, "xb") as file:
            for piece in pieces:
                file.write(piece)
        if like is not None and os.name != "nt":
            os.chmod(part, stat.S_IMODE(like.st_mode) & 0o777)
        if new:
            try:
                os.link(part, path)  # fails if the name was taken meanwhile
                return
            except FileExistsError:
                raise
            except OSError:  # a file system without hard links
                if found_at(path) is not None:
                    raise lcmd_plugin.Error("already_exists", "The name is taken.")
        os.replace(part, path)
    finally:
        if found_at(part) is not None:
            os.remove(part)


def blocks(file, length=None):
    """The contents of `file` from where it is, at most `length` bytes."""
    while length is None or length > 0:
        data = file.read(BLOCK if length is None else min(BLOCK, length))
        if not data:
            return
        if length is not None:
            length -= len(data)
        yield data


def entry_of(path):
    found = os.lstat(path)
    name = os.path.basename(path)
    # Windows has no modes like these.
    mode = None if os.name == "nt" else stat.S_IMODE(found.st_mode)
    if is_folder(found):
        return lcmd_plugin.entry(name, folder=True, modified=found.st_mtime, mode=mode)
    if is_file(found):
        return lcmd_plugin.entry(name, found.st_size, modified=found.st_mtime, mode=mode)
    return None  # links and special files are left out


class Folder(lcmd_plugin.FileSystemPlugin):
    id = "org.example.folder"  # as in plugin.toml
    version = "1.1"

    def call(self, request, method, params):
        name = method.rpartition(".")[2]
        if name in CHANGES:
            settings = (params.get("connection") or {}).get("settings", {})
            # Only an unticked box allows changes: a connection saved before there
            # was one stays read only.
            if settings.get("read_only") is not False:
                raise refused('This place is read only. Untick "Read only" in its '
                              "connection to change files.")
            # The folder of the place is not to be changed itself.
            if not all(params.get(key, "x").strip("/") for key in ("path", "to")):
                raise refused("The folder of the place itself cannot be changed.")
        try:
            return super().call(request, method, params)
        except OSError as error:
            raise failed(error) from error

    def connect(self, target):
        if not os.path.isdir(path_of(target, "/")):
            raise lcmd_plugin.Error("not_found", "There is no such folder.", "folder")

    def list(self, target):
        path = path_of(target)
        if not is_folder(existing(path)):
            raise lcmd_plugin.Error("io", "This is not a folder.")
        try:
            with os.scandir(path) as found:
                for item in found:
                    entry = entry_of(item.path)
                    # Names that are not text cannot be sent.
                    if entry and lcmd_plugin.safe_name(item.name) == item.name:
                        yield entry
        except OSError as error:
            raise failed(error) from error

    def stat(self, target):
        path = path_of(target)
        existing(path)
        return entry_of(path)

    def read(self, target, offset, length):
        try:
            with open_file(path_of(target)) as file:
                file.seek(offset)
                yield from blocks(file, length)
        except OSError as error:
            raise failed(error) from error

    def write(self, target, data):
        path = path_of(target)
        old = free_or_file(path)
        if data.new and old is not None:
            raise lcmd_plugin.Error("already_exists", "The name is taken.")
        if data.offset is None:
            store(path, data, data.new, old)
            return

        def appended():
            with open_file(path) as file:
                left = data.offset
                for piece in blocks(file, data.offset):
                    left -= len(piece)
                    yield piece
                if left:
                    raise lcmd_plugin.Error("io", "The file is shorter than expected.")
            yield from data

        store(path, appended(), like=old)

    def create_folder(self, target):
        os.mkdir(path_of(target))

    def remove(self, target, folder):
        path = path_of(target)
        found = existing(path)
        if not folder:
            if not is_file(found):
                raise lcmd_plugin.Error("io", "This is not a file.")
            os.remove(path)
            return
        try:
            os.rmdir(path)
        except OSError as error:
            if error.errno != errno.ENOTEMPTY:
                raise
            raise lcmd_plugin.Error(
                "io", "The folder is not empty. It may hold links or special files, "
                "which are not shown.") from error

    def rename(self, target, to):
        path, new = path_of(target), path_of(target, to)
        found = existing(path)
        there = found_at(new)
        if there is not None and not (os.path.samestat(found, there) and respelled(path, new)):
            raise lcmd_plugin.Error("already_exists", "The name is taken.")
        os.rename(path, new)

    def copy(self, target, to):
        path, new = path_of(target), path_of(target, to)
        free_or_file(new)
        with open_file(path) as file:
            made = os.fstat(file.fileno())
            store(new, blocks(file), like=made)
        os.utime(new, ns=(made.st_atime_ns, made.st_mtime_ns))

    def set(self, target, modified, mode):
        path = path_of(target)
        found = existing(path)
        if mode is not None and os.name == "nt":
            raise lcmd_plugin.Error("unsupported", "Windows has no such permissions.")
        # A file with a second name, maybe elsewhere, would change there too.
        if is_file(found) and found.st_nlink > 1:
            raise refused("This file also has another name, so it is left as it is.")
        if modified is not None:
            os.utime(path, (modified, modified))
        if mode is not None:
            os.chmod(path, mode & 0o777)

    def space(self, target):
        path = path_of(target)
        existing(path)
        usage = shutil.disk_usage(path)
        return usage.free, usage.total


if __name__ == "__main__":
    lcmd_plugin.serve(Folder())
