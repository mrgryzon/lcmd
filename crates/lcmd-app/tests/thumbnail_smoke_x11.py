#!/usr/bin/env python3
"""Drive the thumbnail self-test with X11 keys; optionally audit AT-SPI buttons."""

import ctypes
import hashlib
import os
from pathlib import Path
import queue
import shutil
import subprocess
import sys
import threading
import time

from viewer_smoke_x11 import png_fixture


def audit_accessibility(pid):
    try:
        import gi
        gi.require_version("Atspi", "2.0")
        from gi.repository import Atspi
    except (ImportError, ValueError) as error:
        raise RuntimeError("AT-SPI Python bindings required for accessibility audit") from error

    Atspi.init()
    desktop = Atspi.get_desktop(0)
    application = None
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline and application is None:
        for index in range(desktop.get_child_count()):
            child = desktop.get_child_at_index(index)
            if child and child.get_process_id() == pid:
                application = child
                break
        if application is None:
            time.sleep(0.1)
    if application is None:
        raise RuntimeError("Application missing from AT-SPI tree")
    pending = [application]
    buttons, unlabeled, focused = [], [], []
    while pending:
        node = pending.pop()
        role = node.get_role()
        name = node.get_name() or ""
        state = node.get_state_set()
        if state.contains(Atspi.StateType.FOCUSED):
            focused.append((node.get_role_name(), name))
        if role in (Atspi.Role.PUSH_BUTTON, Atspi.Role.TOGGLE_BUTTON):
            # Only audit exposed, visible controls, not hidden popovers.
            if state.contains(Atspi.StateType.SHOWING):
                buttons.append(name)
                if not name.strip():
                    unlabeled.append(node.get_role_name())
        pending.extend(filter(None, (node.get_child_at_index(i)
                                    for i in range(node.get_child_count()))))
    print(f"thumbnail-smoke: AT-SPI visible buttons={len(buttons)}, "
          f"unlabeled={len(unlabeled)}, focused={focused}", flush=True)
    if not buttons or unlabeled or not focused:
        raise RuntimeError(f"Accessibility audit failed: unlabeled={unlabeled}, focused={focused}")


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
    x.XQueryTree.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.POINTER(ctypes.c_ulong),
                             ctypes.POINTER(ctypes.c_ulong),
                             ctypes.POINTER(ctypes.POINTER(ctypes.c_ulong)),
                             ctypes.POINTER(ctypes.c_uint)]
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
    x.XSetInputFocus.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_ulong]
    x.XStringToKeysym.argtypes = [ctypes.c_char_p]
    x.XStringToKeysym.restype = ctypes.c_ulong
    x.XKeysymToKeycode.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
    x.XKeysymToKeycode.restype = ctypes.c_uint
    x.XFlush.argtypes = [ctypes.c_void_p]
    x.XFree.argtypes = [ctypes.c_void_p]
    x.XCloseDisplay.argtypes = [ctypes.c_void_p]
    xtst.XTestFakeKeyEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong]
    display = x.XOpenDisplay(None)
    if not display:
        raise RuntimeError("Cannot open X display")
    root = x.XDefaultRootWindow(display)
    pid_atom = x.XInternAtom(display, b"_NET_WM_PID", 0)
    fixture = Path("target") / f"thumbnail-smoke-fixture-{os.getpid()}"
    fixture.mkdir()
    process = None
    accessibility_bus = None
    registry = None
    try:
        data, config, cache = (fixture / name for name in ("data", "config", "cache"))
        for directory in (data, config, cache):
            directory.mkdir()
        if os.environ.get("LCMD_THUMBNAIL_THEME"):
            theme = os.environ["LCMD_THUMBNAIL_THEME"]
            if theme not in ("light", "dark"):
                raise ValueError("LCMD_THUMBNAIL_THEME must be light or dark")
            (config / "lcmd.toml").write_text(f'[appearance]\ntheme = "{theme}"\n')
        for index in range(50):
            (data / f"image-{index:02}.png").write_bytes(png_fixture())
        env = os.environ.copy()
        env.update(GDK_BACKEND="x11", XDG_CACHE_HOME=str(cache.resolve()))
        if env.get("LCMD_THUMBNAIL_A11Y") == "1":
            address = f"unix:path={(fixture / 'atspi-bus').resolve()}"
            accessibility_bus = subprocess.Popen(
                ["dbus-daemon", "--session", "--nofork", "--address", address,
                 "--print-address=1"], stdout=subprocess.PIPE, text=True)
            address = accessibility_bus.stdout.readline().strip()
            if not address:
                raise RuntimeError("Could not start private AT-SPI bus")
            registry_env = env.copy()
            registry_env["AT_SPI_BUS_ADDRESS"] = address
            registry = subprocess.Popen(["/usr/lib/at-spi2-registryd"], env=registry_env)
            env["AT_SPI_BUS_ADDRESS"] = address
            os.environ["AT_SPI_BUS_ADDRESS"] = address
        command = [env.get("LCMD_BINARY", "target/debug/lcmd"), "--self-test",
                   "--scenario", "thumbnail-x11", "--config-dir", str(config),
                   "--left", str(data), "--right", str(data)]
        if env.get("LCMD_THUMBNAIL_SCREENSHOT"):
            command += ["--screenshot", env["LCMD_THUMBNAIL_SCREENSHOT"]]
        process = subprocess.Popen(command, stderr=subprocess.PIPE, text=True, env=env)
        messages = queue.Queue()

        def read_errors():
            for line in process.stderr:
                print(line, end="", file=sys.stderr, flush=True)
                messages.put(line)

        threading.Thread(target=read_errors, daemon=True).start()

        def find_window():
            pending = [root]
            window = None
            while pending:
                candidate = pending.pop()
                actual_type, actual_format = ctypes.c_ulong(), ctypes.c_int()
                count, remaining = ctypes.c_ulong(), ctypes.c_ulong()
                value = ctypes.POINTER(ctypes.c_ubyte)()
                x.XGetWindowProperty(display, candidate, pid_atom, 0, 1, 0, 0,
                                     ctypes.byref(actual_type), ctypes.byref(actual_format),
                                     ctypes.byref(count), ctypes.byref(remaining), ctypes.byref(value))
                pid = (ctypes.cast(value, ctypes.POINTER(ctypes.c_ulong))[0]
                       if value and count.value and actual_format.value == 32 else None)
                if value:
                    x.XFree(value)
                attrs = WindowAttributes()
                if (pid == process.pid
                        and x.XGetWindowAttributes(display, candidate, ctypes.byref(attrs))
                        and attrs.map_state == 2):
                    window = candidate
                    break
                root_return, parent, count = ctypes.c_ulong(), ctypes.c_ulong(), ctypes.c_uint()
                children = ctypes.POINTER(ctypes.c_ulong)()
                if x.XQueryTree(display, candidate, ctypes.byref(root_return), ctypes.byref(parent),
                                ctypes.byref(children), ctypes.byref(count)):
                    pending.extend(children[i] for i in range(count.value))
                    if children:
                        x.XFree(children)
            if not window:
                raise RuntimeError("Application window not found")
            return window

        def send(key):
            window = find_window()
            x.XSetInputFocus(display, window, 1, 0)
            code = x.XKeysymToKeycode(display, x.XStringToKeysym(key.encode()))
            if not code:
                raise RuntimeError(f"No X11 keycode for {key}")
            xtst.XTestFakeKeyEvent(display, code, 1, 0)
            xtst.XTestFakeKeyEvent(display, code, 0, 0)
            x.XFlush(display)

        deadline = time.monotonic() + 65
        passed = False
        reached_last = False
        while time.monotonic() < deadline:
            try:
                line = messages.get(timeout=0.1)
            except queue.Empty:
                if process.poll() is not None:
                    break
                continue
            if "thumbnail-smoke: mode-start" in line:
                def report_three_seconds():
                    time.sleep(3)
                    count = len(list((cache / "thumbnails" / "normal").glob("*.png")))
                    print(f"thumbnail-smoke: cached {count}/50 three seconds after mode start",
                          flush=True)

                threading.Thread(target=report_three_seconds, daemon=True).start()
            elif "thumbnail-smoke: Down" in line:
                if env.get("LCMD_THUMBNAIL_A11Y") == "1":
                    audit_accessibility(process.pid)
                send("Down")
            elif "thumbnail-smoke: Tab-" in line:
                if "Tab-left" in line and env.get("LCMD_THUMBNAIL_A11Y") == "1":
                    audit_accessibility(process.pid)
                send("Tab")
            elif "thumbnail-smoke: browse" in line:
                if env.get("LCMD_THUMBNAIL_A11Y") == "1":
                    audit_accessibility(process.pid)
                for _ in range(55):
                    send("Down")
                    time.sleep(0.08)
            elif "thumbnail-smoke: reached last item" in line:
                reached_last = True
                if env.get("LCMD_THUMBNAIL_X11_SCREENSHOT"):
                    subprocess.run(
                        ["import", "-window", str(find_window()),
                         env["LCMD_THUMBNAIL_X11_SCREENSHOT"]],
                        check=True, timeout=5)
            elif "thumbnail-smoke: passed" in line:
                passed = True
        result = process.wait(timeout=5)
        cached = {path.name for path in (cache / "thumbnails" / "normal").glob("*.png")}
        expected = {
            hashlib.md5((data / f"image-{index:02}.png").resolve().as_uri().encode(),
                        usedforsecurity=False).hexdigest() + ".png"
            for index in range(50)
        }
        count = len(cached & expected)
        print(f"thumbnail-smoke: cached {count}/50 at exit "
              f"(reached last item={reached_last})", flush=True)
        if result or not passed:
            raise RuntimeError(f"Thumbnail self-test failed (exit={result}, passed={passed})")
        if cached != expected:
            raise RuntimeError(f"Unexpected cache entries: missing={len(expected - cached)}, "
                               f"extra={len(cached - expected)}")
    finally:
        if process and process.poll() is None:
            process.terminate()
            process.wait(timeout=5)
        for service in (registry, accessibility_bus):
            if service and service.poll() is None:
                service.terminate()
                service.wait(timeout=5)
        x.XCloseDisplay(display)
        shutil.rmtree(fixture)


if __name__ == "__main__":
    main()
