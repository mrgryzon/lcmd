#!/usr/bin/env python3
"""Verify ZIP browsing, viewing, extraction, packing, modification, and testing.

LCMD_ARCHIVE_SMOKE_SCREENSHOT selects the screenshot path, also captured on failure.
A sibling screenshot with a "-viewer" suffix captures the verified F3 text view.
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
import uuid
import zipfile


def main():
    # LCMD_VIEWER_MODE: window_overlay (default) or separate_window.
    mode = os.environ.get("LCMD_VIEWER_MODE", "window_overlay")
    inline = mode == "window_overlay"
    repo = Path(__file__).resolve().parents[3]
    binary = Path(os.environ.get("LCMD_BINARY", str(repo / "target/debug/lcmd")))
    if not binary.is_absolute():
        binary = repo / binary
    screenshot = Path(os.environ.get(
        "LCMD_ARCHIVE_SMOKE_SCREENSHOT",
        str(repo / "target/archive-smoke/archive-browsing.png"),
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
        # Inline, the header bar and toolbar sit above the text area.
        text_y = 260 if inline else 30
        if not x.XTranslateCoordinates(
            display, window, root, 40, text_y,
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
                    raise RuntimeError("Archive viewer did not close on Escape")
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

    with tempfile.TemporaryDirectory(prefix="lcmd-archive-smoke-") as directory:
        root_dir = Path(directory)
        source, destination = root_dir / "source", root_dir / "destination"
        config = root_dir / "config"
        source.mkdir()
        destination.mkdir()
        config.mkdir()
        (config / "lcmd.toml").write_text(f'[viewer]\nopen_in = "{mode}"\n')
        (source / "a-decoy.txt").write_text("not the archive\n")
        added_payload = b"step 23 added file\x00\xff\n"
        (destination / "a-added.bin").write_bytes(added_payload)
        payload = bytes(range(256)) * 37 + b"step 22 archive smoke\n"
        viewer_text = (
            "F3 archive text verification\n"
            f"Unique payload: {uuid.uuid4().hex}\n"
            "Read from the ZIP member, not the decoy or binary file.\n"
        )
        archive = source / "z-fixture.zip"
        with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED) as output:
            output.writestr("a-viewer.txt", viewer_text)
            output.writestr("step22-payload.bin", payload)
        broken_archive = source / "b-broken.zip"
        with zipfile.ZipFile(broken_archive, "w", compression=zipfile.ZIP_STORED) as output:
            output.writestr("broken.txt", "corrupt this payload")
        broken_bytes = bytearray(broken_archive.read_bytes())
        broken_bytes[broken_bytes.index(b"corrupt this payload")] ^= 0xff
        broken_archive.write_bytes(broken_bytes)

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

            with tempfile.TemporaryDirectory(prefix="lcmd-archive-screens-") as screens:
                baseline = Path(screens) / "parent.png"
                archive_view = Path(screens) / "archive.png"
                returned = Path(screens) / "returned.png"
                # The listing includes ".." before the decoy and ZIP.
                send_key("End")
                time.sleep(0.4)
                capture(baseline)
                send_key("Return")

                deadline = time.monotonic() + 10
                while time.monotonic() < deadline:
                    capture(archive_view)
                    if differing_pixels(baseline, archive_view) > 4000:
                        break
                    time.sleep(0.2)
                else:
                    raise RuntimeError("Enter did not visibly open the generated ZIP")

                time.sleep(0.5)
                capture(screenshot)

                # Row 0 of every listing is the synthetic ".." parent row, which
                # F3 ignores; Down selects the first member, a-viewer.txt.
                send_key("Home")
                send_key("Down")
                send_key("F3")
                deadline = time.monotonic() + 10
                viewer = find_window(viewer=True)
                while viewer is None and time.monotonic() < deadline:
                    if process.poll() is not None:
                        raise RuntimeError("Application exited before opening the F3 viewer")
                    time.sleep(0.05)
                    viewer = find_window(viewer=True)
                if viewer is None:
                    raise RuntimeError("F3 did not open an archive viewer window")
                actual_text = None
                deadline = time.monotonic() + 10
                while time.monotonic() < deadline:
                    focus_viewer_text(viewer)
                    send_key("a", control=True, window=viewer)
                    send_key("c", control=True, window=viewer)
                    actual_text = read_clipboard()
                    if actual_text == viewer_text:
                        break
                    time.sleep(0.1)
                else:
                    raise RuntimeError(
                        f"F3 displayed text mismatch: expected {viewer_text!r}, "
                        f"clipboard {actual_text!r}"
                    )
                send_key("Home", control=True, window=viewer)
                capture(viewer_screenshot)
                print(
                    f"archive-smoke-x11: F3 clipboard exactly matched {len(viewer_text)} "
                    f"characters: {actual_text!r}; viewer screenshot {viewer_screenshot}"
                )
                close_viewer(viewer)

                send_key("BackSpace")
                deadline = time.monotonic() + 10
                while time.monotonic() < deadline:
                    capture(returned)
                    if differing_pixels(baseline, returned) <= 4000:
                        break
                    time.sleep(0.2)
                else:
                    raise RuntimeError(
                        "Backspace did not restore the containing listing and selected ZIP"
                    )

                send_key("Return")
                deadline = time.monotonic() + 10
                while time.monotonic() < deadline:
                    capture(returned)
                    if differing_pixels(baseline, returned) > 4000:
                        break
                    time.sleep(0.2)
                else:
                    raise RuntimeError("Could not re-enter the ZIP before extraction")

                send_key("End")
                send_key("F5")
                time.sleep(0.5)
                for _ in range(7):
                    send_key("Tab")
                send_key("Return")

            extracted = destination / "step22-payload.bin"
            deadline = time.monotonic() + 20
            while time.monotonic() < deadline:
                if process.poll() is not None:
                    raise RuntimeError("Application exited before extraction completed")
                if extracted.is_file() and extracted.read_bytes() == payload:
                    break
                time.sleep(0.1)
            else:
                actual = extracted.read_bytes() if extracted.is_file() else None
                raise RuntimeError(f"F5 did not extract the expected bytes: {actual!r}")

            send_key("BackSpace")
            time.sleep(0.5)
            send_key("F5", alt=True)
            # The Pack dialog's default action is Pack: Enter from the focused
            # archive path packs, whatever the option rows below it are.
            time.sleep(0.5)
            send_key("Return")
            packed = destination / "z-fixture.zip.zip"
            deadline = time.monotonic() + 20
            while time.monotonic() < deadline:
                if packed.is_file():
                    break
                time.sleep(0.1)
            else:
                raise RuntimeError("Alt+F5 did not create the requested ZIP")
            with zipfile.ZipFile(packed) as output:
                assert output.testzip() is None
                assert output.namelist() == ["z-fixture.zip"]

            # Keep the ZIP open in the left panel and copy a local file from the right.
            send_key("Return")
            time.sleep(0.5)
            send_key("Tab")
            send_key("Home")
            send_key("Down")
            send_key("F5")

            def wait_for_archive_contents(expected, action):
                deadline = time.monotonic() + 20
                actual = None
                while time.monotonic() < deadline:
                    if process.poll() is not None:
                        raise RuntimeError(f"Application exited while {action}")
                    with zipfile.ZipFile(archive) as output:
                        names = output.namelist()
                        actual = {name: output.read(name) for name in names}
                        if (len(names) == len(expected) and actual == expected
                                and output.testzip() is None):
                            return
                    time.sleep(0.1)
                raise RuntimeError(f"{action} did not produce expected ZIP contents: {actual!r}")

            original_contents = {
                "a-viewer.txt": viewer_text.encode(),
                "step22-payload.bin": payload,
            }
            added_contents = {**original_contents, "a-added.bin": added_payload}
            wait_for_archive_contents(added_contents, "F5 adding to the open ZIP")

            # Select the first member (row 0 is the ".." parent row) and delete it.
            send_key("Tab")
            send_key("Home")
            send_key("Down")
            send_key("F8")
            time.sleep(0.5)
            send_key("Return")
            wait_for_archive_contents(
                {"step22-payload.bin": payload, "a-added.bin": added_payload},
                "F8 deleting a ZIP entry",
            )

            send_key("BackSpace")
            time.sleep(0.5)
            send_key("Home")
            send_key("Down")
            send_key("Down")
            before_error_screenshot = screenshot.with_name(
                f"{screenshot.stem}-before-failed-test{screenshot.suffix}",
            )
            capture(before_error_screenshot)
            send_key("F9", alt=True, shift=True)
            error_screenshot = screenshot.with_name(
                f"{screenshot.stem}-failed-test{screenshot.suffix}",
            )
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline:
                capture(error_screenshot)
                if differing_pixels(before_error_screenshot, error_screenshot) > 4000:
                    break
                time.sleep(0.2)
            else:
                raise RuntimeError("Failed archive test did not surface a visible error")
            print(
                "archive-smoke-x11: Enter browsed ZIP; Backspace restored the selected "
                f"archive; F5 extracted {len(payload)} bytes; Alt+F5 packed and validated a ZIP; "
                "F5 added a file to the open ZIP; F8 deleted a ZIP entry; "
                f"Alt+Shift+F9 surfaced a failed CRC test; screenshot {screenshot}"
            )
        except Exception:
            try:
                capture(screenshot)
                print(f"archive-smoke-x11: failure screenshot {screenshot}", file=sys.stderr)
            except (OSError, RuntimeError, subprocess.TimeoutExpired) as error:
                print(f"archive-smoke-x11: failure screenshot failed: {error}", file=sys.stderr)
            raise
        finally:
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=5)
            x.XCloseDisplay(display)


if __name__ == "__main__":
    raise SystemExit(main())
