#!/usr/bin/env python3
"""GUI integration test for command-line opening and org.freedesktop.FileManager1.

Run it on a headless X server and a PRIVATE session bus so it can neither
touch the user's session nor collide with a real FileManager1 owner:

    env -u WAYLAND_DISPLAY GDK_BACKEND=x11 xvfb-run -a \
        dbus-run-session -- python3 crates/lcmd-app/tests/file_manager_open_x11.py \
        target/debug/lcmd

Checks (via the window title, which shows the active location):
  * `lcmd FILE` opens the containing directory;
  * the process owns the FileManager1 name;
  * ShowItems / ShowFolders move the running instance;
  * a second `lcmd DIR` forwards to the running instance and exits 0;
  * with nothing running, D-Bus activation needs a service file in
    $XDG_DATA_DIRS/dbus-1/services (not covered here).
"""
import os
import pathlib
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(pathlib.Path(__file__).parent))
from window_titles_x11 import titles  # noqa: E402


def wait_title(suffix, timeout=15):
    deadline = time.time() + timeout
    while time.time() < deadline:
        if any(t.endswith(suffix) for t in titles()):
            return
        time.sleep(0.2)
    sys.exit(f"FAIL: no window title ending in {suffix!r}; have {titles()!r}")


def gdbus(method, uris):
    quoted = "[" + ",".join(f"'{u}'" for u in uris) + "]"
    return subprocess.run(
        ["gdbus", "call", "--session", "--dest", "org.freedesktop.FileManager1",
         "--object-path", "/org/freedesktop/FileManager1",
         "--method", f"org.freedesktop.FileManager1.{method}", quoted, ""],
        capture_output=True, text=True, timeout=30)


def main():
    binary = os.path.abspath(sys.argv[1])
    with tempfile.TemporaryDirectory(prefix="lcmd-open-") as root:
        root = pathlib.Path(root)
        for name in ("one", "two", "three four"):
            (root / name).mkdir()
            (root / name / "file.txt").write_text(name)
        cfg = root / "xdg"
        env = dict(os.environ, XDG_CONFIG_HOME=str(cfg / "c"),
                   XDG_STATE_HOME=str(cfg / "s"), XDG_DATA_HOME=str(cfg / "d"))
        app = subprocess.Popen([binary, str(root / "one" / "file.txt")], env=env)
        try:
            wait_title(f"— {root}/one")
            names = subprocess.run(
                ["gdbus", "call", "--session", "--dest", "org.freedesktop.DBus",
                 "--object-path", "/org/freedesktop/DBus", "--method",
                 "org.freedesktop.DBus.ListNames"], capture_output=True, text=True)
            assert "org.freedesktop.FileManager1" in names.stdout, names.stdout

            result = gdbus("ShowItems", [f"file://{root}/three%20four/file.txt"])
            assert result.returncode == 0, result.stderr
            wait_title(f"— {root}/three four")

            result = gdbus("ShowFolders", [f"file://{root}/two"])
            assert result.returncode == 0, result.stderr
            wait_title(f"— {root}/two")

            assert gdbus("ShowItems", ["file:///definitely/missing"]).returncode != 0

            forwarded = subprocess.run([binary, str(root / "one")], env=env, timeout=30)
            assert forwarded.returncode == 0
            wait_title(f"— {root}/one")
        finally:
            app.terminate()
            app.wait(timeout=10)
    print("file-manager-open: passed")


if __name__ == "__main__":
    main()
