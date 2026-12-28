#!/usr/bin/env python3
"""Run the layout smoke scenario on an X11 display without a window manager."""

import ctypes
import os
from pathlib import Path
import queue
import subprocess
import sys
import tempfile
import threading
import time
import tomllib


def read_config(directory):
    """The settings of the split configuration files (settings.toml and state.toml)."""
    config = {}
    for name in ("settings.toml", "state.toml"):
        for section, values in tomllib.loads(Path(directory, name).read_text()).items():
            if isinstance(values, dict):
                config.setdefault(section, {}).update(values)
            else:
                config[section] = values
    return config


def main():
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
    x.XResizeWindow.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_uint, ctypes.c_uint]
    x.XSetInputFocus.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_ulong]
    x.XStringToKeysym.argtypes = [ctypes.c_char_p]
    x.XStringToKeysym.restype = ctypes.c_ulong
    x.XKeysymToKeycode.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
    x.XKeysymToKeycode.restype = ctypes.c_uint
    xtst.XTestFakeKeyEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong]
    x.XFlush.argtypes = [ctypes.c_void_p]
    x.XFree.argtypes = [ctypes.c_void_p]
    x.XCloseDisplay.argtypes = [ctypes.c_void_p]
    error_handler_type = ctypes.CFUNCTYPE(ctypes.c_int, ctypes.c_void_p, ctypes.c_void_p)
    error_handler = error_handler_type(lambda _display, _event: 0)
    x.XSetErrorHandler.argtypes = [error_handler_type]
    x.XSetErrorHandler(error_handler)
    display = x.XOpenDisplay(None)
    if not display:
        raise SystemExit("Cannot open X display")
    root = x.XDefaultRootWindow(display)
    binary = os.environ.get("LCMD_BINARY", "target/debug/lcmd")
    for visible in (False, True):
        with tempfile.TemporaryDirectory(prefix="lcmd-layout-standalone-") as directory:
            Path(directory, "lcmd.toml").write_text(
                f"[appearance]\nshow_button_bar = {str(visible).lower()}\n"
            )
            subprocess.run([
                binary, "--self-test", "--scenario", "layout", "--config-dir", directory,
                "--left", directory, "--right", directory,
            ], check=True, timeout=15)
            config = read_config(directory)
            if config["appearance"]["show_button_bar"] != visible:
                raise RuntimeError("Standalone smoke did not preserve button-bar visibility")
    with tempfile.TemporaryDirectory(prefix="lcmd-layout-") as directory:
        Path(directory, "lcmd.toml").write_text("[appearance]\nshow_button_bar = false\n")
        env = os.environ.copy()
        env["LCMD_LAYOUT_MENU_KEYS"] = "1"
        process = subprocess.Popen([
            binary, "--self-test", "--scenario", "layout-resize", "--config-dir", directory,
            "--left", directory, "--right", directory,
        ], stderr=subprocess.PIPE, text=True, env=env)
        messages = queue.Queue()

        def read_errors():
            for line in process.stderr:
                print(line, end="", file=sys.stderr)
                messages.put(line)

        threading.Thread(target=read_errors, daemon=True).start()

        def wait_for(message):
            deadline = time.monotonic() + 12
            while time.monotonic() < deadline:
                try:
                    line = messages.get(timeout=0.1)
                    if message in line:
                        return
                except queue.Empty:
                    if process.poll() is not None:
                        raise RuntimeError("Application exited before " + message)
            raise RuntimeError("Timed out waiting for " + message)

        try:
            window = None
            for _ in range(100):
                root_return = ctypes.c_ulong()
                parent = ctypes.c_ulong()
                children = ctypes.POINTER(ctypes.c_ulong)()
                count = ctypes.c_uint()
                if not x.XQueryTree(display, root, ctypes.byref(root_return), ctypes.byref(parent),
                                    ctypes.byref(children), ctypes.byref(count)):
                    raise RuntimeError("Cannot query X windows")
                for i in range(count.value):
                    name = ctypes.c_void_p()
                    if x.XFetchName(display, children[i], ctypes.byref(name)) and name.value:
                        title = ctypes.string_at(name.value)
                        x.XFree(name)
                        if title.startswith(b"lcmd"):
                            window = children[i]
                            break
                if children:
                    x.XFree(children)
                if window:
                    break
                if process.poll() is not None:
                    raise RuntimeError("Application exited before opening a window")
                time.sleep(0.05)
            if not window:
                raise RuntimeError("Application window not found")
            wait_for("layout-smoke: resize narrow")
            if process.poll() is None:
                x.XResizeWindow(display, window, 700, 800)
                x.XFlush(display)
            wait_for("layout-smoke: resize wide")
            if process.poll() is None:
                x.XResizeWindow(display, window, 1280, 800)
                x.XFlush(display)
            wait_for("layout-smoke: send menu key")
            x.XSetInputFocus(display, window, 1, 0)
            for key, message in [(os.environ.get("LCMD_LAYOUT_MENU_KEY", "F9"), "layout-smoke: send menu down"),
                                 ("Down", None)]:
                code = x.XKeysymToKeycode(display, x.XStringToKeysym(key.encode()))
                if not code:
                    raise RuntimeError(f"No X11 keycode for {key}")
                xtst.XTestFakeKeyEvent(display, code, 1, 0)
                xtst.XTestFakeKeyEvent(display, code, 0, 0)
                x.XFlush(display)
                if message:
                    wait_for(message)
            result = process.wait(timeout=15)
            if result:
                return result
            config = read_config(directory)
            if (config["appearance"]["show_button_bar"]
                    or config["layout"]["orientation"] != "auto"
                    or config["layout"].get("visible_panels", "both") != "both"
                    or config["layout"]["panel_ratio"] <= 0.5):
                raise RuntimeError("Layout/visibility settings were not persisted")
            return 0
        finally:
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=5)
            x.XCloseDisplay(display)


if __name__ == "__main__":
    raise SystemExit(main())
