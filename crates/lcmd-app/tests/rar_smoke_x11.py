#!/usr/bin/env python3
"""Verify read-only RAR support: Enter opens a .rar, a folder is entered, F3 previews a member,
F5 extracts a member to the other panel, and F8 / F6 / F7 are refused without touching the archive.

The archive is the committed fixture crates/lcmd-formats/tests/fixtures/rar/rar5.rar (or $LCMD_RAR_FIXTURE).
LCMD_RAR_SMOKE_SCREENSHOT selects the screenshot path, also captured on failure.
A sibling "-viewer" screenshot shows the F3 view and a "-refused" one the read-only toast.
Requires X11/XTest, ImageMagick import/compare, and Python GObject GTK 4 bindings.
"""

import ctypes
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import time
import shutil


def main():
    # LCMD_VIEWER_MODE: window_overlay (default) or separate_window.
    mode = os.environ.get("LCMD_VIEWER_MODE", "window_overlay")
    inline = mode == "window_overlay"
    repo = Path(__file__).resolve().parents[3]
    binary = Path(os.environ.get("LCMD_BINARY", str(repo / "target/debug/lcmd")))
    if not binary.is_absolute():
        binary = repo / binary
    screenshot = Path(os.environ.get(
        "LCMD_RAR_SMOKE_SCREENSHOT",
        str(repo / "target/rar-smoke/rar-browsing.png"),
    )).resolve()
    screenshot.parent.mkdir(parents=True, exist_ok=True)
    viewer_screenshot = screenshot.with_name(f"{screenshot.stem}-viewer{screenshot.suffix}")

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
    x.XGetTransientForHint.argtypes = [
        ctypes.c_void_p, ctypes.c_ulong, ctypes.POINTER(ctypes.c_ulong),
    ]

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

    x.XGetWindowAttributes.argtypes = [
        ctypes.c_void_p, ctypes.c_ulong, ctypes.POINTER(WindowAttributes),
    ]
    x.XTranslateCoordinates.argtypes = [
        ctypes.c_void_p, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_int, ctypes.c_int,
        ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_int),
        ctypes.POINTER(ctypes.c_ulong),
    ]
    x.XStringToKeysym.argtypes = [ctypes.c_char_p]
    x.XStringToKeysym.restype = ctypes.c_ulong
    x.XKeysymToKeycode.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
    x.XKeysymToKeycode.restype = ctypes.c_uint
    x.XSetInputFocus.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_ulong]
    x.XFlush.argtypes = [ctypes.c_void_p]
    x.XFree.argtypes = [ctypes.c_void_p]
    x.XCloseDisplay.argtypes = [ctypes.c_void_p]
    x.XInternAtom.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int]
    x.XInternAtom.restype = ctypes.c_ulong
    x.XGetWindowProperty.argtypes = [
        ctypes.c_void_p, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_long, ctypes.c_long,
        ctypes.c_int, ctypes.c_ulong, ctypes.POINTER(ctypes.c_ulong),
        ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_ulong),
        ctypes.POINTER(ctypes.c_ulong), ctypes.POINTER(ctypes.POINTER(ctypes.c_ubyte)),
    ]

    class ClientMessage(ctypes.Structure):
        _fields_ = [
            ("type", ctypes.c_int), ("serial", ctypes.c_ulong),
            ("send_event", ctypes.c_int), ("display", ctypes.c_void_p),
            ("window", ctypes.c_ulong), ("message_type", ctypes.c_ulong),
            ("format", ctypes.c_int), ("data", ctypes.c_long * 5),
        ]

    class Event(ctypes.Union):
        _fields_ = [("client", ClientMessage), ("padding", ctypes.c_long * 24)]

    x.XSendEvent.argtypes = [
        ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_long,
        ctypes.POINTER(Event),
    ]
    error_handler_type = ctypes.CFUNCTYPE(ctypes.c_int, ctypes.c_void_p, ctypes.c_void_p)
    error_handler = error_handler_type(lambda _display, _event: 0)
    x.XSetErrorHandler.argtypes = [error_handler_type]
    x.XSetErrorHandler(error_handler)
    xtst.XTestFakeKeyEvent.argtypes = [
        ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong,
    ]
    xtst.XTestFakeMotionEvent.argtypes = [
        ctypes.c_void_p, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_ulong,
    ]
    xtst.XTestFakeButtonEvent.argtypes = [
        ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong,
    ]

    display = x.XOpenDisplay(None)
    if not display:
        raise SystemExit("Cannot open X display")
    root = x.XDefaultRootWindow(display)
    pid_atom = x.XInternAtom(display, b"_NET_WM_PID", 0)
    process = None

    name_atom = x.XInternAtom(display, b"_NET_WM_NAME", 0)
    utf8_atom = x.XInternAtom(display, b"UTF8_STRING", 0)

    def window_title(window):
        actual_type, actual_format = ctypes.c_ulong(), ctypes.c_int()
        count, remaining = ctypes.c_ulong(), ctypes.c_ulong()
        value = ctypes.POINTER(ctypes.c_ubyte)()
        x.XGetWindowProperty(
            display, window, name_atom, 0, 1024, 0, utf8_atom,
            ctypes.byref(actual_type), ctypes.byref(actual_format),
            ctypes.byref(count), ctypes.byref(remaining), ctypes.byref(value),
        )
        text = bytes(value[:count.value]).decode("utf-8", "replace") if value and count.value else ""
        if value:
            x.XFree(value)
        return text

    def find_window(viewer=False):
        if viewer and inline:
            # The inline viewer is the main window itself, titled "Viewer — ...".
            main = find_window()
            if main is not None and window_title(main).startswith("Viewer — "):
                return main
            return None
        main_window = find_window() if viewer else None
        pending = [root]
        while pending:
            window = pending.pop()
            attrs = WindowAttributes()
            mapped = (x.XGetWindowAttributes(display, window, ctypes.byref(attrs))
                      and attrs.map_state == 2)
            parent_window = ctypes.c_ulong()
            if (viewer and mapped and main_window is not None
                    and x.XGetTransientForHint(display, window, ctypes.byref(parent_window))
                    and parent_window.value == main_window):
                return window
            if not viewer and mapped:
                actual_type, actual_format = ctypes.c_ulong(), ctypes.c_int()
                count, remaining = ctypes.c_ulong(), ctypes.c_ulong()
                value = ctypes.POINTER(ctypes.c_ubyte)()
                x.XGetWindowProperty(
                    display, window, pid_atom, 0, 1, 0, 0,
                    ctypes.byref(actual_type), ctypes.byref(actual_format),
                    ctypes.byref(count), ctypes.byref(remaining), ctypes.byref(value),
                )
                pid = (ctypes.cast(value, ctypes.POINTER(ctypes.c_ulong))[0]
                       if value and count.value and actual_format.value == 32 else None)
                if value:
                    x.XFree(value)
                if (process is not None and pid == process.pid
                        and not x.XGetTransientForHint(
                            display, window, ctypes.byref(parent_window),
                        )):
                    return window
            root_return, parent = ctypes.c_ulong(), ctypes.c_ulong()
            count = ctypes.c_uint()
            children = ctypes.POINTER(ctypes.c_ulong)()
            if x.XQueryTree(
                display, window, ctypes.byref(root_return), ctypes.byref(parent),
                ctypes.byref(children), ctypes.byref(count),
            ):
                pending.extend(children[index] for index in range(count.value))
                if children:
                    x.XFree(children)
        return None

    def find_main_window():
        return find_window()

    def send_key(key, control=False, alt=False, shift=False, window=None):
        deadline = time.monotonic() + 5
        window = window if window is not None else find_main_window()
        while window is None and time.monotonic() < deadline:
            time.sleep(0.05)
            window = find_main_window()
        if window is None:
            raise RuntimeError("Application window not found")
        code = x.XKeysymToKeycode(display, x.XStringToKeysym(key.encode()))
        if not code:
            raise RuntimeError(f"No X11 keycode for {key}")
        x.XSetInputFocus(display, window, 1, 0)
        modifiers = [
            (control, b"Control_L"),
            (alt, b"Alt_L"),
            (shift, b"Shift_L"),
        ]
        pressed = []
        for enabled, name in modifiers:
            if enabled:
                modifier = x.XKeysymToKeycode(display, x.XStringToKeysym(name))
                if not modifier:
                    raise RuntimeError(f"No X11 keycode for {name.decode()}")
                xtst.XTestFakeKeyEvent(display, modifier, 1, 0)
                pressed.append(modifier)
        xtst.XTestFakeKeyEvent(display, code, 1, 0)
        xtst.XTestFakeKeyEvent(display, code, 0, 0)
        for modifier in reversed(pressed):
            xtst.XTestFakeKeyEvent(display, modifier, 0, 0)
        x.XFlush(display)
        time.sleep(0.12)

    def read_clipboard():
        result = subprocess.run(
            [sys.executable, "-c", """
import gi
gi.require_version("Gdk", "4.0")
gi.require_version("Gtk", "4.0")
from gi.repository import Gdk, GLib, Gtk
Gtk.init()
loop = GLib.MainLoop()
result = []
def completed(clipboard, task):
    try:
        result.append(clipboard.read_text_finish(task))
    except GLib.Error as error:
        result.append(error)
    loop.quit()
Gdk.Display.get_default().get_clipboard().read_text_async(None, completed)
loop.run()
if isinstance(result[0], GLib.Error):
    raise result[0]
print(result[0] or "", end="")
"""],
            env={**os.environ, "GDK_BACKEND": "x11"},
            capture_output=True, text=True, timeout=5,
        )
        if result.returncode:
            raise RuntimeError(f"Could not read viewer clipboard: {result.stderr.strip()}")
        return result.stdout

    def focus_viewer_text(window):
        screen_x, screen_y, child = ctypes.c_int(), ctypes.c_int(), ctypes.c_ulong()
        if not x.XTranslateCoordinates(
            display, window, root, 40, 260 if inline else 30,
            ctypes.byref(screen_x), ctypes.byref(screen_y), ctypes.byref(child),
        ):
            raise RuntimeError("Could not locate archive viewer text on screen")
        x.XSetInputFocus(display, window, 1, 0)
        xtst.XTestFakeMotionEvent(display, -1, screen_x.value, screen_y.value, 0)
        xtst.XTestFakeButtonEvent(display, 1, 1, 0)
        xtst.XTestFakeButtonEvent(display, 1, 0, 0)
        x.XFlush(display)
        time.sleep(0.12)

    def close_viewer(window):
        if inline:
            # A real Escape key press closes the inline viewer.
            send_key("Escape", window=window)
            deadline = time.monotonic() + 5
            while find_window(viewer=True) is not None:
                if time.monotonic() >= deadline:
                    raise RuntimeError("Viewer did not close on Escape")
                time.sleep(0.05)
            return
        event = Event()
        event.client.type = 33  # ClientMessage
        event.client.display = display
        event.client.window = window
        event.client.message_type = x.XInternAtom(display, b"WM_PROTOCOLS", 0)
        event.client.format = 32
        event.client.data[0] = x.XInternAtom(display, b"WM_DELETE_WINDOW", 0)
        if not x.XSendEvent(display, window, 0, 0, ctypes.byref(event)):
            raise RuntimeError("Could not request closing the archive viewer")
        x.XFlush(display)
        deadline = time.monotonic() + 5
        while find_window(viewer=True) is not None:
            if time.monotonic() >= deadline:
                raise RuntimeError("Archive viewer did not close")
            time.sleep(0.05)

    def capture(path):
        result = subprocess.run(
            ["import", "-window", "root", str(path)],
            capture_output=True, text=True, timeout=10,
        )
        if result.returncode:
            raise RuntimeError(f"Could not capture X11 screen: {result.stderr.strip()}")
        if not path.is_file() or path.stat().st_size < 1000:
            raise RuntimeError(f"Missing or unusably small screenshot: {path}")

    def differing_pixels(first, second):
        result = subprocess.run(
            ["compare", "-metric", "AE", str(first), str(second), "null:"],
            capture_output=True, text=True, timeout=10,
        )
        if result.returncode not in (0, 1):
            raise RuntimeError(f"Could not compare X11 screenshots: {result.stderr.strip()}")
        try:
            return round(float(result.stderr.split()[0]))
        except (IndexError, ValueError) as error:
            raise RuntimeError(f"Unexpected screenshot comparison output: {result.stderr}") from error

    with tempfile.TemporaryDirectory(prefix="lcmd-rar-smoke-") as directory:
        root_dir = Path(directory)
        source, destination = root_dir / "source", root_dir / "destination"
        config = root_dir / "config"
        source.mkdir()
        destination.mkdir()
        config.mkdir()
        (config / "lcmd.toml").write_text(f'[viewer]\nopen_in = "{mode}"\n')
        fixture = Path(os.environ.get(
            "LCMD_RAR_FIXTURE", str(repo / "crates/lcmd-formats/tests/fixtures/rar/rar5.rar")))
        archive = source / "fixture.rar"
        shutil.copy(fixture, archive)
        original_archive = archive.read_bytes()
        env = {**os.environ, "GDK_BACKEND": "x11"}
        process = subprocess.Popen(
            [
                str(binary), "--config-dir", str(config),
                "--left", str(source), "--right", str(destination),
            ],
            cwd=repo, env=env, stderr=subprocess.PIPE, text=True,
        )

        def read_errors():
            for line in process.stderr:
                print(line, end="", file=sys.stderr)

        threading.Thread(target=read_errors, daemon=True).start()

        def wait_changed(reference, current, what, threshold=4000):
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline:
                capture(current)
                if differing_pixels(reference, current) > threshold:
                    return
                time.sleep(0.2)
            raise RuntimeError(what)

        try:
            deadline = time.monotonic() + 15
            window = find_main_window()
            while window is None and time.monotonic() < deadline:
                if process.poll() is not None:
                    raise RuntimeError("Application exited before opening its window")
                time.sleep(0.05)
                window = find_main_window()
            if window is None:
                raise RuntimeError("Application window not found")
            x.XSetInputFocus(display, window, 1, 0)
            x.XFlush(display)
            time.sleep(1)

            with tempfile.TemporaryDirectory(prefix="lcmd-rar-screens-") as screens:
                baseline = Path(screens) / "parent.png"
                archive_view = Path(screens) / "archive.png"
                folder_view = Path(screens) / "folder.png"
                after = Path(screens) / "after.png"
                # Rows: "..", fixture.rar. Enter opens the RAR.
                send_key("End")
                time.sleep(0.4)
                capture(baseline)
                send_key("Return")
                wait_changed(baseline, archive_view, "Enter did not visibly open the RAR")
                time.sleep(0.5)
                capture(screenshot)

                # Rows: "..", docs, empty, inner.zip, readme.txt. Enter the docs folder.
                send_key("Home")
                send_key("Down")
                send_key("Return")
                wait_changed(
                    archive_view, folder_view, "Enter did not enter the docs folder", 300)
                time.sleep(0.4)

                # Rows: "..", deep, guide.txt, zazolc.txt. F3 previews guide.txt.
                send_key("Home")
                send_key("Down")
                send_key("Down")
                send_key("F3")
                viewer = None
                deadline = time.monotonic() + 10
                while viewer is None and time.monotonic() < deadline:
                    if process.poll() is not None:
                        raise RuntimeError("Application exited before opening the F3 viewer")
                    time.sleep(0.05)
                    viewer = find_window(viewer=True)
                if viewer is None:
                    raise RuntimeError("F3 did not open a viewer window for the RAR member")
                expected_text = "guide text\n"
                actual_text = None
                deadline = time.monotonic() + 10
                while time.monotonic() < deadline:
                    focus_viewer_text(viewer)
                    send_key("a", control=True, window=viewer)
                    send_key("c", control=True, window=viewer)
                    actual_text = read_clipboard()
                    if actual_text == expected_text:
                        break
                    time.sleep(0.1)
                else:
                    raise RuntimeError(
                        f"F3 text mismatch: expected {expected_text!r}, clipboard {actual_text!r}")
                capture(viewer_screenshot)
                close_viewer(viewer)

                # F5 on guide.txt copies it to the right panel (same dialog flow as ZIP).
                send_key("F5")
                time.sleep(0.5)
                for _ in range(7):
                    send_key("Tab")
                send_key("Return")
            extracted = destination / "guide.txt"
            deadline = time.monotonic() + 20
            while time.monotonic() < deadline:
                if process.poll() is not None:
                    raise RuntimeError("Application exited before extraction completed")
                if extracted.is_file() and extracted.read_bytes() == b"guide text\n":
                    break
                time.sleep(0.1)
            else:
                actual = extracted.read_bytes() if extracted.is_file() else None
                raise RuntimeError(f"F5 did not extract the expected bytes: {actual!r}")

            # F8, F7 and F6 are refused with a read-only message and change nothing.
            refused_screenshot = screenshot.with_name(
                f"{screenshot.stem}-refused{screenshot.suffix}")
            send_key("F8")
            time.sleep(0.6)
            capture(refused_screenshot)
            send_key("F7")
            time.sleep(0.4)
            send_key("F6")
            time.sleep(0.4)
            if process.poll() is not None:
                raise RuntimeError("Application exited while refusing RAR writes")
            if archive.read_bytes() != original_archive:
                raise RuntimeError("The RAR archive was modified")
            if sorted(p.name for p in destination.iterdir()) != ["guide.txt"]:
                raise RuntimeError("A refused write still created files in the other panel")
            print(
                "rar-smoke-x11: Enter opened the RAR; Enter entered docs; F3 showed "
                f"{expected_text!r}; F5 extracted guide.txt; F8/F7/F6 left the archive untouched; "
                f"screenshots {screenshot}, {viewer_screenshot}, {refused_screenshot}"
            )
        except Exception:
            try:
                capture(screenshot)
                print(f"rar-smoke-x11: failure screenshot {screenshot}", file=sys.stderr)
            except (OSError, RuntimeError, subprocess.TimeoutExpired) as error:
                print(f"rar-smoke-x11: failure screenshot failed: {error}", file=sys.stderr)
            raise
        finally:
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=5)
            x.XCloseDisplay(display)


if __name__ == "__main__":
    raise SystemExit(main())
