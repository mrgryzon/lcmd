#!/usr/bin/env python3
"""Drive the viewer self-test with real X11 key events."""

import ctypes
import os
from pathlib import Path
import queue
import shutil
import struct
import subprocess
import sys
import threading
import time
import zlib


def png_fixture():
    def chunk(kind, data):
        return (struct.pack(">I", len(data)) + kind + data
                + struct.pack(">I", zlib.crc32(kind + data)))

    width, height = 80, 60
    rows = b"".join(
        b"\0" + b"".join(bytes((x * 3, y * 4, 180)) for x in range(width))
        for y in range(height)
    )
    return (b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))


def run(mode):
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
    x.XResizeWindow.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_uint, ctypes.c_uint]
    x.XStringToKeysym.argtypes = [ctypes.c_char_p]
    x.XStringToKeysym.restype = ctypes.c_ulong
    x.XKeysymToKeycode.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
    x.XKeysymToKeycode.restype = ctypes.c_uint
    x.XFlush.argtypes = [ctypes.c_void_p]
    x.XCloseDisplay.argtypes = [ctypes.c_void_p]
    error_handler_type = ctypes.CFUNCTYPE(ctypes.c_int, ctypes.c_void_p, ctypes.c_void_p)
    error_handler = error_handler_type(lambda _display, _event: 0)
    x.XSetErrorHandler.argtypes = [error_handler_type]
    x.XSetErrorHandler(error_handler)
    xtst.XTestFakeKeyEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong]
    display = x.XOpenDisplay(None)
    if not display:
        raise SystemExit("Cannot open X display")
    root = x.XDefaultRootWindow(display)
    pid_atom = x.XInternAtom(display, b"_NET_WM_PID", 0)

    name_atom = x.XInternAtom(display, b"_NET_WM_NAME", 0)
    utf8_atom = x.XInternAtom(display, b"UTF8_STRING", 0)

    def window_title(window):
        actual_type, actual_format = ctypes.c_ulong(), ctypes.c_int()
        count, remaining = ctypes.c_ulong(), ctypes.c_ulong()
        value = ctypes.POINTER(ctypes.c_ubyte)()
        x.XGetWindowProperty(display, window, name_atom, 0, 1024, 0, utf8_atom,
                             ctypes.byref(actual_type), ctypes.byref(actual_format),
                             ctypes.byref(count), ctypes.byref(remaining), ctypes.byref(value))
        text = bytes(value[:count.value]).decode("utf-8", "replace") if value and count.value else ""
        if value:
            x.XFree(value)
        return text

    def find_main(title_prefix=None):
        pending = [root]
        while pending:
            window = pending.pop()
            actual_type, actual_format = ctypes.c_ulong(), ctypes.c_int()
            count, remaining = ctypes.c_ulong(), ctypes.c_ulong()
            value = ctypes.POINTER(ctypes.c_ubyte)()
            x.XGetWindowProperty(display, window, pid_atom, 0, 1, 0, 0,
                                 ctypes.byref(actual_type), ctypes.byref(actual_format),
                                 ctypes.byref(count), ctypes.byref(remaining), ctypes.byref(value))
            pid = (ctypes.cast(value, ctypes.POINTER(ctypes.c_ulong))[0]
                   if value and count.value and actual_format.value == 32 else None)
            if value:
                x.XFree(value)
            attrs = WindowAttributes()
            if (pid == process.pid and x.XGetWindowAttributes(display, window, ctypes.byref(attrs))
                    and attrs.map_state == 2
                    and (title_prefix is None or window_title(window).startswith(title_prefix))):
                return window
            root_return, parent, count = ctypes.c_ulong(), ctypes.c_ulong(), ctypes.c_uint()
            children = ctypes.POINTER(ctypes.c_ulong)()
            if x.XQueryTree(display, window, ctypes.byref(root_return), ctypes.byref(parent),
                            ctypes.byref(children), ctypes.byref(count)):
                pending.extend(children[i] for i in range(count.value))
                if children:
                    x.XFree(children)
        return None

    def send_key(key, control=False, title_prefix=None):
        deadline = time.monotonic() + 5
        window = find_main(title_prefix)
        while not window and time.monotonic() < deadline:
            time.sleep(0.05)
            window = find_main(title_prefix)
        if not window:
            raise RuntimeError("Mapped application window not found")
        x.XSetInputFocus(display, window, 1, 0)
        ctrl = x.XKeysymToKeycode(display, x.XStringToKeysym(b"Control_L"))
        code = x.XKeysymToKeycode(display, x.XStringToKeysym(key.encode()))
        if not code or (control and not ctrl):
            raise RuntimeError(f"No X11 keycode for {key}")
        if control:
            xtst.XTestFakeKeyEvent(display, ctrl, 1, 0)
        xtst.XTestFakeKeyEvent(display, code, 1, 0)
        xtst.XTestFakeKeyEvent(display, code, 0, 0)
        if control:
            xtst.XTestFakeKeyEvent(display, ctrl, 0, 0)
        x.XFlush(display)

    fixture = Path("target") / f"viewer-smoke-fixture-{os.getpid()}"
    fixture.mkdir()
    process = None
    try:
        data, config = fixture / "data", fixture / "config"
        data.mkdir()
        config.mkdir()
        (data / "a-text.txt").write_text("alpha\nneedle target\nomega\n")
        (data / "b-image.png").write_bytes(png_fixture())
        (data / "c-binary.bin").write_bytes(b"\0\x01\x02binary preview")
        (data / "d-binary.bin").write_bytes(
            b"\0\xff\xfe first\xc3\x28 line\n\0\0 second\0\n" + bytes(range(256)) + b"\n")
        (config / "lcmd.toml").write_text(f'[viewer]\nopen_in = "{mode}"\n')
        env = os.environ.copy()
        env["GDK_BACKEND"] = "x11"
        screenshot_directory = None
        if "LCMD_VIEWER_SMOKE_SCREENSHOTS" in env:
            screenshot_directory = Path(env["LCMD_VIEWER_SMOKE_SCREENSHOTS"]) / mode
            screenshot_directory.mkdir(parents=True, exist_ok=True)
            env["LCMD_VIEWER_SMOKE_SCREENSHOTS"] = str(screenshot_directory)
        binary = env.get("LCMD_BINARY", "target/debug/lcmd")
        process = subprocess.Popen(
            [binary, "--self-test", "--scenario", "viewer-x11",
             "--config-dir", str(config), "--left", str(data), "--right", str(data)],
            stderr=subprocess.PIPE, text=True, env=env,
        )
        messages = queue.Queue()

        def read_errors():
            for line in process.stderr:
                print(line, end="", file=sys.stderr)
                messages.put(line)

        threading.Thread(target=read_errors, daemon=True).start()
        deadline = time.monotonic() + 40
        passed = False
        while time.monotonic() < deadline:
            try:
                line = messages.get(timeout=0.1)
            except queue.Empty:
                if process.poll() is not None:
                    break
                continue
            if "viewer-smoke: F3-" in line:
                send_key("F3")
            elif "viewer-smoke: Esc-" in line:
                # Inline: the main window shows the viewer. Separate: the viewer
                # is its own window and must receive the key.
                key = "q" if "Esc-q-" in line else "Escape"
                send_key(key, title_prefix=None if mode == "window_overlay" else "Viewer — ")
            elif "viewer-smoke: Key" in line:
                # A real 1 (text) / 2 (hex) key press in the viewer.
                key = "1" if "Key1-" in line else "2"
                send_key(key, title_prefix=None if mode == "window_overlay" else "Viewer — ")
            elif "viewer-smoke: CtrlQ-" in line:
                if "CtrlQ-open" in line:
                    window = find_main()
                    if not window:
                        raise RuntimeError("Mapped application window not found for resize")
                    x.XResizeWindow(display, window, 630, 470)
                    x.XFlush(display)
                send_key("q", control=True)
            elif "viewer-smoke: passed" in line:
                passed = True
        else:
            raise RuntimeError("Viewer smoke timed out")
        result = process.wait(timeout=5)
        if result or not passed:
            raise RuntimeError(f"Viewer smoke exited with {result}, passed marker={passed}")
        if screenshot_directory is not None:
            expected = (
                "text-search.png", "image.png", "hex.png", "hex-offset.png",
                "hex-search.png", "binary-text.png", "quick-text.png", "quick-image.png", "quick-hex.png",
            )
            missing = [
                name for name in expected
                if not (screenshot_directory / name).is_file()
                or (screenshot_directory / name).stat().st_size == 0
            ]
            if missing:
                raise RuntimeError(f"Viewer smoke screenshots missing or empty: {missing}")
        return 0
    finally:
        if process and process.poll() is None:
            process.terminate()
            process.wait(timeout=5)
        shutil.rmtree(fixture)
        x.XCloseDisplay(display)


def main():
    modes = sys.argv[1:] or ["window_overlay", "separate_window"]
    for mode in modes:
        print(f"viewer-smoke-x11: mode {mode}", file=sys.stderr)
        run(mode)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
