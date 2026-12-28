#!/usr/bin/env python3
"""Drive the configured Quick filter shortcut and Escape on an isolated X11 display."""

import ctypes
import os
from pathlib import Path
import queue
import subprocess
import sys
import tempfile
import threading
import time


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
    x.XFetchName.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.POINTER(ctypes.c_void_p)]
    x.XGetWindowAttributes.argtypes = [ctypes.c_void_p, ctypes.c_ulong,
                                       ctypes.POINTER(WindowAttributes)]
    x.XInternAtom.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int]
    x.XInternAtom.restype = ctypes.c_ulong
    x.XGetWindowProperty.argtypes = [
        ctypes.c_void_p, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_long, ctypes.c_long,
        ctypes.c_int, ctypes.c_ulong, ctypes.POINTER(ctypes.c_ulong),
        ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_ulong),
        ctypes.POINTER(ctypes.c_ulong), ctypes.POINTER(ctypes.POINTER(ctypes.c_ubyte)),
    ]
    x.XFree.argtypes = [ctypes.c_void_p]
    x.XSetInputFocus.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_ulong]
    x.XStringToKeysym.argtypes = [ctypes.c_char_p]
    x.XStringToKeysym.restype = ctypes.c_ulong
    x.XKeysymToKeycode.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
    x.XKeysymToKeycode.restype = ctypes.c_uint
    x.XFlush.argtypes = [ctypes.c_void_p]
    x.XCloseDisplay.argtypes = [ctypes.c_void_p]
    xtst.XTestFakeKeyEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong]
    display = x.XOpenDisplay(None)
    if not display:
        raise RuntimeError("Cannot open X display")
    root = x.XDefaultRootWindow(display)
    pid_atom = x.XInternAtom(display, b"_NET_WM_PID", 0)

    def focus_window():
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
            pid = (ctypes.cast(value, ctypes.POINTER(ctypes.c_ulong))[0]
                   if value and items.value and actual_format.value == 32 else None)
            if value:
                x.XFree(value)
            attrs = WindowAttributes()
            if (pid == process.pid and x.XGetWindowAttributes(display, children[i],
                                                              ctypes.byref(attrs))
                    and attrs.map_state == 2):
                found = children[i]
                break
        if children:
            x.XFree(children)
        if found is None:
            return False
        x.XSetInputFocus(display, found, 1, 0)
        return True

    def key(name, control=False):
        deadline = time.monotonic() + 5
        while not focus_window():
            if time.monotonic() >= deadline:
                raise RuntimeError("Application window not found")
            time.sleep(0.05)
        ctrl = x.XKeysymToKeycode(display, x.XStringToKeysym(b"Control_L"))
        code = x.XKeysymToKeycode(display, x.XStringToKeysym(name.encode()))
        if not code or not ctrl:
            raise RuntimeError(f"No X11 keycode for {name}")
        if control:
            xtst.XTestFakeKeyEvent(display, ctrl, 1, 0)
        xtst.XTestFakeKeyEvent(display, code, 1, 0)
        xtst.XTestFakeKeyEvent(display, code, 0, 0)
        if control:
            xtst.XTestFakeKeyEvent(display, ctrl, 0, 0)
        x.XFlush(display)

    with tempfile.TemporaryDirectory(prefix="lcmd-quick-filter-") as directory:
        root_dir = Path(directory)
        files = root_dir / "files"
        config = root_dir / "config"
        files.mkdir()
        config.mkdir()
        for name in ("alpha.txt", "beta.txt"):
            (files / name).write_text(name)
        shortcut = os.environ.get("LCMD_QUICK_FILTER_TEST_SHORTCUT", "g")
        if shortcut != "s":
            (config / "lcmd.toml").write_text(
                f'[keymap.bindings]\n"panel.quick-search" = ["<Control>{shortcut}"]\n'
            )
        process = subprocess.Popen(
            [os.environ.get("LCMD_BINARY", "target/debug/lcmd"), "--self-test",
             "--scenario", "quick-filter-x11", "--config-dir", str(config),
             "--left", str(files), "--right", str(files)],
            stderr=subprocess.PIPE, text=True,
        )
        messages = queue.Queue()

        def read_errors():
            for line in process.stderr:
                print(line, end="", file=sys.stderr)
                messages.put(line)

        threading.Thread(target=read_errors, daemon=True).start()
        try:
            deadline = time.monotonic() + 30
            while time.monotonic() < deadline:
                try:
                    line = messages.get(timeout=0.1)
                except queue.Empty:
                    if process.poll() is not None:
                        break
                    continue
                if "quick-filter-smoke: open" in line:
                    key(shortcut, control=True)
                    key("a")
                    key("l")
                elif "quick-filter-smoke: reenter-focused" in line:
                    key(shortcut, control=True)
                    key("x")
                elif "quick-filter-smoke: reenter" in line:
                    key(shortcut, control=True)
                elif "quick-filter-smoke: escape" in line:
                    key("Escape")
                elif "quick-filter-smoke: passed" in line:
                    if process.wait(timeout=5) != 0:
                        raise RuntimeError("Quick filter self-test failed")
                    return
            raise RuntimeError("Quick filter self-test failed or timed out")
        finally:
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=5)
            x.XCloseDisplay(display)


if __name__ == "__main__":
    main()
