#!/usr/bin/env python3
"""Exercise panel arrow navigation with real X11 keys and isolated app handlers."""

import ctypes
import os
from pathlib import Path
import queue
import subprocess
import sys
import tempfile
import threading
import time
import zipfile


def main():
    class WindowAttributes(ctypes.Structure):
        _fields_ = [
            ("x", ctypes.c_int), ("y", ctypes.c_int), ("width", ctypes.c_int),
            ("height", ctypes.c_int), ("border_width", ctypes.c_int),
            ("depth", ctypes.c_int), ("visual", ctypes.c_void_p),
            ("root", ctypes.c_ulong), ("class_", ctypes.c_int),
            ("bit_gravity", ctypes.c_int), ("win_gravity", ctypes.c_int),
            ("backing_store", ctypes.c_int), ("backing_planes", ctypes.c_ulong),
            ("backing_pixel", ctypes.c_ulong), ("save_under", ctypes.c_int),
            ("colormap", ctypes.c_ulong), ("map_installed", ctypes.c_int),
            ("map_state", ctypes.c_int), ("all_event_masks", ctypes.c_long),
            ("your_event_mask", ctypes.c_long), ("do_not_propagate_mask", ctypes.c_long),
            ("override_redirect", ctypes.c_int), ("screen", ctypes.c_void_p),
        ]

    x = ctypes.CDLL("libX11.so.6")
    xtst = ctypes.CDLL("libXtst.so.6")
    x.XOpenDisplay.argtypes = [ctypes.c_char_p]
    x.XOpenDisplay.restype = ctypes.c_void_p
    x.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
    x.XDefaultRootWindow.restype = ctypes.c_ulong
    x.XQueryTree.argtypes = [
        ctypes.c_void_p, ctypes.c_ulong, ctypes.POINTER(ctypes.c_ulong),
        ctypes.POINTER(ctypes.c_ulong), ctypes.POINTER(ctypes.POINTER(ctypes.c_ulong)),
        ctypes.POINTER(ctypes.c_uint),
    ]
    x.XInternAtom.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int]
    x.XInternAtom.restype = ctypes.c_ulong
    x.XGetWindowProperty.argtypes = [
        ctypes.c_void_p, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_long, ctypes.c_long,
        ctypes.c_int, ctypes.c_ulong, ctypes.POINTER(ctypes.c_ulong),
        ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_ulong),
        ctypes.POINTER(ctypes.c_ulong), ctypes.POINTER(ctypes.POINTER(ctypes.c_ubyte)),
    ]
    x.XGetWindowAttributes.argtypes = [ctypes.c_void_p, ctypes.c_ulong,
                                       ctypes.POINTER(WindowAttributes)]
    x.XFetchName.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.POINTER(ctypes.c_void_p)]
    x.XFree.argtypes = [ctypes.c_void_p]
    x.XSetInputFocus.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_ulong]
    x.XStringToKeysym.argtypes = [ctypes.c_char_p]
    x.XStringToKeysym.restype = ctypes.c_ulong
    x.XKeysymToKeycode.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
    x.XKeysymToKeycode.restype = ctypes.c_uint
    x.XFlush.argtypes = [ctypes.c_void_p]
    x.XCloseDisplay.argtypes = [ctypes.c_void_p]
    xtst.XTestFakeKeyEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong]
    xtst.XTestFakeMotionEvent.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_ulong]
    xtst.XTestFakeButtonEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong]
    display = x.XOpenDisplay(None)
    if not display:
        raise RuntimeError("Cannot open X display")
    root = x.XDefaultRootWindow(display)
    pid_atom = x.XInternAtom(display, b"_NET_WM_PID", 0)

    def focus_window(pid, dialog):
        root_return, parent, count = ctypes.c_ulong(), ctypes.c_ulong(), ctypes.c_uint()
        children = ctypes.POINTER(ctypes.c_ulong)()
        if not x.XQueryTree(display, root, ctypes.byref(root_return), ctypes.byref(parent),
                            ctypes.byref(children), ctypes.byref(count)):
            raise RuntimeError("Cannot query X windows")
        found = None
        for i in range(count.value):
            actual_type, actual_format = ctypes.c_ulong(), ctypes.c_int()
            items, remaining = ctypes.c_ulong(), ctypes.c_ulong()
            value = ctypes.POINTER(ctypes.c_ubyte)()
            x.XGetWindowProperty(display, children[i], pid_atom, 0, 1, 0, 0,
                                 ctypes.byref(actual_type), ctypes.byref(actual_format),
                                 ctypes.byref(items), ctypes.byref(remaining), ctypes.byref(value))
            window_pid = (ctypes.cast(value, ctypes.POINTER(ctypes.c_ulong))[0]
                          if value and items.value and actual_format.value == 32 else None)
            if value:
                x.XFree(value)
            attributes = WindowAttributes()
            name_ptr = ctypes.c_void_p()
            x.XFetchName(display, children[i], ctypes.byref(name_ptr))
            title = ctypes.string_at(name_ptr).decode(errors="replace") if name_ptr.value else ""
            if name_ptr.value:
                x.XFree(name_ptr)
            if (window_pid == pid
                    and x.XGetWindowAttributes(display, children[i], ctypes.byref(attributes))
                    and attributes.map_state == 2
                    # The pattern dialog is an in-window dialog, not a window.
                    and title != "Filter by pattern"):
                found = children[i]
                break
        if children:
            x.XFree(children)
        if found is None:
            raise RuntimeError("Application window not found")
        x.XSetInputFocus(display, found, 1, 0)

    def key(pid, name):
        dialog = name.startswith("Dialog+")
        if dialog:
            name = name.removeprefix("Dialog+")
        focus_window(pid, dialog)
        names = name.split("+")
        codes = [x.XKeysymToKeycode(display, x.XStringToKeysym(
            ("Shift_L" if part == "Shift" else part).encode())) for part in names]
        if not all(codes):
            raise RuntimeError(f"No X11 keycode for {name}")
        for code in codes:
            xtst.XTestFakeKeyEvent(display, code, 1, 0)
        for code in reversed(codes):
            xtst.XTestFakeKeyEvent(display, code, 0, 0)
        x.XFlush(display)

    def click(pid, coordinates):
        focus_window(pid, False)
        a, b = map(float, coordinates.split())
        xtst.XTestFakeMotionEvent(display, -1, round(a), round(b), 0)
        xtst.XTestFakeButtonEvent(display, 1, 1, 0)
        xtst.XTestFakeButtonEvent(display, 1, 0, 0)
        x.XFlush(display)

    try:
        with tempfile.TemporaryDirectory(prefix="lcmd-arrows-") as directory:
            root_dir = Path(directory)
            files, config, data, bin_dir = [root_dir / name for name in
                                            ("files", "config", "data", "bin")]
            for path in (files, config, data / "applications", bin_dir):
                path.mkdir(parents=True)
            (data / "glib-2.0").mkdir()
            (data / "glib-2.0" / "schemas").symlink_to("/usr/share/glib-2.0/schemas")
            (data / "mime").symlink_to("/usr/share/mime")
            (files / "folder").mkdir()
            for name in ("first.txt", "other.txt"):
                (files / "folder" / name).write_text("fixture")
            (files / "file.txt").write_text("fixture")
            with zipfile.ZipFile(files / "archive.zip", "w") as archive:
                archive.writestr("nested/item.txt", "fixture")
            (files / "link").symlink_to("folder", target_is_directory=True)
            marker = root_dir / "external-launch"
            fake = bin_dir / "fake-open"
            fake.write_text(f"#!/bin/sh\nprintf launched > '{marker}'\n")
            fake.chmod(0o755)
            (bin_dir / "xdg-open").symlink_to(fake)
            (data / "applications" / "fake.desktop").write_text(
                f"[Desktop Entry]\nType=Application\nName=Fake\nExec={fake} %f\n"
                "MimeType=text/plain;application/zip;\n"
            )
            (config / "mimeapps.list").write_text(
                "[Default Applications]\ntext/plain=fake.desktop;\napplication/zip=fake.desktop;\n"
            )
            for configured in (False, True):
                # A single-file configuration is read only while none of the
                # split files the first run wrote exists.
                for written in config.glob("*.toml"):
                    written.unlink()
                (config / "lcmd.toml").write_text(
                    '[keymap.bindings]\n"panel.view-brief" = ["Right"]\n'
                    if configured else ""
                )
                env = os.environ.copy()
                env.update({
                    "XDG_CONFIG_HOME": str(config), "XDG_DATA_HOME": str(data),
                    "XDG_DATA_DIRS": str(data), "PATH": f"{bin_dir}:{env['PATH']}",
                    "DBUS_SESSION_BUS_ADDRESS": f"unix:path={root_dir}/no-session-bus",
                    "GIO_USE_PORTALS": "0",
                })
                if configured:
                    env["LCMD_ARROW_CONFIGURED"] = "1"
                else:
                    env.pop("LCMD_ARROW_CONFIGURED", None)
                process = subprocess.Popen(
                    [os.environ.get("LCMD_BINARY", "target/debug/lcmd"), "--self-test",
                     "--scenario", "arrow-navigation-x11", "--config-dir", str(config),
                     "--left", str(files), "--right", str(files)],
                    stderr=subprocess.PIPE, text=True, env=env,
                )
                messages = queue.Queue()

                def read_errors():
                    for line in process.stderr:
                        print(line, end="", file=sys.stderr)
                        messages.put(line)

                threading.Thread(target=read_errors, daemon=True).start()
                try:
                    deadline = time.monotonic() + 65
                    passed = False
                    while time.monotonic() < deadline:
                        try:
                            line = messages.get(timeout=0.1)
                        except queue.Empty:
                            if process.poll() is not None:
                                break
                            continue
                        prefix = "arrow-navigation-smoke: key "
                        if prefix in line:
                            key(process.pid, line.split(prefix, 1)[1].strip())
                        elif "arrow-navigation-smoke: click " in line:
                            click(process.pid, line.split("arrow-navigation-smoke: click ", 1)[1].strip())
                        elif "arrow-navigation-smoke: passed" in line:
                            passed = True
                            break
                    if not passed or process.wait(timeout=5) != 0:
                        raise RuntimeError("Arrow navigation self-test failed or timed out")
                    if marker.exists():
                        raise RuntimeError("Right attempted to launch an external application")
                finally:
                    if process.poll() is None:
                        process.terminate()
                        process.wait(timeout=5)
    finally:
        x.XCloseDisplay(display)


if __name__ == "__main__":
    main()
