"""An example of a file system plugin: a folder of this computer as a place of
its own, read-only. See docs/PLUGINS.md."""

import os
import stat

import lcmd_plugin

CODES = {FileNotFoundError: "not_found", PermissionError: "permission_denied"}


def path_of(target):
    # lcmd never sends "." or ".." as a name.
    return os.path.join(target.settings["folder"], *target.names)


def entry_of(path):
    found = os.lstat(path)
    name = os.path.basename(path)
    if stat.S_ISDIR(found.st_mode):
        return lcmd_plugin.entry(name, folder=True, modified=found.st_mtime)
    if stat.S_ISREG(found.st_mode):
        return lcmd_plugin.entry(name, found.st_size, modified=found.st_mtime)
    return None  # links and special files are left out


def failed(error):
    return lcmd_plugin.Error(CODES.get(type(error), "io"), str(error))


class Folder(lcmd_plugin.FileSystemPlugin):
    id = "org.example.folder"  # as in plugin.toml
    version = "1.0"

    def list(self, target):
        try:
            with os.scandir(path_of(target)) as found:
                for item in found:
                    entry = entry_of(item.path)
                    # Names that are not text cannot be sent.
                    if entry and lcmd_plugin.safe_name(item.name) == item.name:
                        yield entry
        except OSError as error:
            raise failed(error) from error

    def stat(self, target):
        try:
            entry = entry_of(path_of(target))
        except OSError as error:
            raise failed(error) from error
        if entry is None:
            raise lcmd_plugin.Error("not_found", "not a file or folder")
        return entry

    def read(self, target, offset, length):
        # Without `ranges` in the manifest, lcmd reads whole files.
        try:
            with open(path_of(target), "rb") as file:
                while data := file.read(65536):
                    yield data
        except OSError as error:
            raise failed(error) from error


lcmd_plugin.serve(Folder())
