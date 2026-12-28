#!/usr/bin/env python3
"""Verify an actual X11 click selects the inactive panel's path."""

import ctypes
import os
import queue
import subprocess
import sys
import threading
import time


def click(pid, x_pos, y_pos):
    x = ctypes.CDLL("libX11.so.6")
    xtst = ctypes.CDLL("libXtst.so.6")
    x.XOpenDisplay.argtypes = [ctypes.c_char_p]
    x.XOpenDisplay.restype = ctypes.c_void_p
    x.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
    x.XDefaultRootWindow.restype = ctypes.c_ulong
    x.XDefaultScreen.argtypes = [ctypes.c_void_p]
    x.XDefaultScreen.restype = ctypes.c_int
    x.XDisplayWidth.argtypes = [ctypes.c_void_p, ctypes.c_int]
    x.XDisplayWidth.restype = ctypes.c_int
    x.XDisplayHeight.argtypes = [ctypes.c_void_p, ctypes.c_int]
    x.XDisplayHeight.restype = ctypes.c_int
    x.XMoveWindow.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_int]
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
    x.XTranslateCoordinates.argtypes = [
        ctypes.c_void_p, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_int, ctypes.c_int,
        ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_int),
        ctypes.POINTER(ctypes.c_ulong),
    ]
    x.XGetGeometry.argtypes = [
        ctypes.c_void_p, ctypes.c_ulong, ctypes.POINTER(ctypes.c_ulong),
        ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_int),
        ctypes.POINTER(ctypes.c_uint), ctypes.POINTER(ctypes.c_uint),
        ctypes.POINTER(ctypes.c_uint), ctypes.POINTER(ctypes.c_uint),
    ]
    x.XQueryPointer.argtypes = [
        ctypes.c_void_p, ctypes.c_ulong, ctypes.POINTER(ctypes.c_ulong),
        ctypes.POINTER(ctypes.c_ulong), ctypes.POINTER(ctypes.c_int),
        ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_int),
        ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_uint),
    ]
    x.XSetInputFocus.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_ulong]
    x.XFree.argtypes = [ctypes.c_void_p]
    x.XFlush.argtypes = [ctypes.c_void_p]
    x.XSync.argtypes = [ctypes.c_void_p, ctypes.c_int]
    x.XCloseDisplay.argtypes = [ctypes.c_void_p]
    xtst.XTestFakeMotionEvent.argtypes = [
        ctypes.c_void_p, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_ulong,
    ]
    xtst.XTestFakeButtonEvent.argtypes = [
        ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong,
    ]
    display = x.XOpenDisplay(None)
    if not display:
        raise RuntimeError("Cannot open X display")
    root = x.XDefaultRootWindow(display)
    atom = x.XInternAtom(display, b"_NET_WM_PID", 0)
    root_return, parent, count = ctypes.c_ulong(), ctypes.c_ulong(), ctypes.c_uint()
    children = ctypes.POINTER(ctypes.c_ulong)()
    if not x.XQueryTree(display, root, ctypes.byref(root_return), ctypes.byref(parent),
                        ctypes.byref(children), ctypes.byref(count)):
        raise RuntimeError("Cannot query X windows")
    target = None
    for index in range(count.value):
        actual_type, actual_format = ctypes.c_ulong(), ctypes.c_int()
        items, remaining = ctypes.c_ulong(), ctypes.c_ulong()
        value = ctypes.POINTER(ctypes.c_ubyte)()
        x.XGetWindowProperty(display, children[index], atom, 0, 1, 0, 0,
                             ctypes.byref(actual_type), ctypes.byref(actual_format),
                             ctypes.byref(items), ctypes.byref(remaining), ctypes.byref(value))
        window_pid = (ctypes.cast(value, ctypes.POINTER(ctypes.c_ulong))[0]
                      if value and items.value and actual_format.value == 32 else None)
        if value:
            x.XFree(value)
        geometry_root = ctypes.c_ulong()
        gx, gy = ctypes.c_int(), ctypes.c_int()
        width, height, border, depth = (ctypes.c_uint() for _ in range(4))
        x.XGetGeometry(display, children[index], ctypes.byref(geometry_root),
                       ctypes.byref(gx), ctypes.byref(gy), ctypes.byref(width),
                       ctypes.byref(height), ctypes.byref(border), ctypes.byref(depth))
        if window_pid == pid and width.value > 100 and height.value > 100:
            target = children[index]
            break
    x.XFree(children)
    if target is None:
        raise RuntimeError("Test window not found")
    screen = x.XDefaultScreen(display)
    x.XMoveWindow(display, target, x.XDisplayWidth(display, screen) // 2 - x_pos,
                  x.XDisplayHeight(display, screen) // 2 - y_pos)
    x.XSync(display, 0)
    root_x, root_y, child = ctypes.c_int(), ctypes.c_int(), ctypes.c_ulong()
    if not x.XTranslateCoordinates(display, target, root, x_pos, y_pos,
                                   ctypes.byref(root_x), ctypes.byref(root_y),
                                   ctypes.byref(child)):
        raise RuntimeError("Cannot translate click coordinates")
    x.XSetInputFocus(display, target, 1, 0)
    xtst.XTestFakeMotionEvent(display, -1, root_x.value, root_y.value, 0)
    x.XSync(display, 0)
    query_root, query_child = ctypes.c_ulong(), ctypes.c_ulong()
    rx, ry, wx, wy, mask = ctypes.c_int(), ctypes.c_int(), ctypes.c_int(), ctypes.c_int(), ctypes.c_uint()
    x.XQueryPointer(display, root, ctypes.byref(query_root), ctypes.byref(query_child),
                    ctypes.byref(rx), ctypes.byref(ry), ctypes.byref(wx), ctypes.byref(wy), ctypes.byref(mask))
    if (rx.value, ry.value) != (root_x.value, root_y.value):
        raise RuntimeError("Pointer could not reach path control")
    time.sleep(0.1)
    xtst.XTestFakeButtonEvent(display, 1, 1, 0)
    x.XSync(display, 0)
    time.sleep(0.1)
    xtst.XTestFakeButtonEvent(display, 1, 0, 0)
    x.XFlush(display)
    x.XSync(display, 0)
    time.sleep(0.2)
    x.XCloseDisplay(display)


def keys(names):
    x = ctypes.CDLL("libX11.so.6")
    xtst = ctypes.CDLL("libXtst.so.6")
    x.XOpenDisplay.argtypes = [ctypes.c_char_p]
    x.XOpenDisplay.restype = ctypes.c_void_p
    x.XStringToKeysym.argtypes = [ctypes.c_char_p]
    x.XStringToKeysym.restype = ctypes.c_ulong
    x.XKeysymToKeycode.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
    x.XKeysymToKeycode.restype = ctypes.c_uint
    x.XSync.argtypes = [ctypes.c_void_p, ctypes.c_int]
    x.XCloseDisplay.argtypes = [ctypes.c_void_p]
    xtst.XTestFakeKeyEvent.argtypes = [
        ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong,
    ]
    display = x.XOpenDisplay(None)
    if not display:
        raise RuntimeError("Cannot open X display")
    for name, pressed in names:
        code = x.XKeysymToKeycode(display, x.XStringToKeysym(name.encode()))
        if not code:
            raise RuntimeError(f"No X11 keycode for {name}")
        xtst.XTestFakeKeyEvent(display, code, pressed, 0)
    x.XSync(display, 0)
    time.sleep(0.2)
    x.XCloseDisplay(display)


def main():
    env = os.environ.copy()
    env["LCMD_PATH_CLICK_TEST"] = "1"
    process = subprocess.Popen(
        ["cargo", "test", "-p", "lcmd-app", "--offline",
         "path_controls_complete_navigate_and_keep_panels_independent", "--",
         "--ignored", "--test-threads=1", "--nocapture"],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, env=env,
    )
    messages = queue.Queue()

    def read_output():
        for line in process.stdout:
            print(line, end="", file=sys.stderr)
            messages.put(line)

    threading.Thread(target=read_output, daemon=True).start()
    clicked = False
    try:
        deadline = time.monotonic() + 60
        while time.monotonic() < deadline:
            try:
                line = messages.get(timeout=0.1)
            except queue.Empty:
                if process.poll() is not None:
                    break
                continue
            if "path-click-test:" in line:
                pid, x_pos, y_pos = line.split("path-click-test:")[1].split()
                pid, x_pos, y_pos = int(pid), int(float(x_pos)), int(float(y_pos))
                click(pid, x_pos, y_pos)
                clicked = True
            elif "path-key-test: choose" in line:
                keys([("Down", 1), ("Down", 0), ("Down", 1), ("Down", 0),
                      ("Up", 1), ("Up", 0),
                      ("Return", 1), ("Return", 0)])
            elif "path-key-test: escape" in line:
                keys([("Escape", 1), ("Escape", 0)])
            elif "path-key-test: shortcut" in line:
                keys([("Control_L", 1), ("g", 1), ("g", 0), ("Control_L", 0)])
            elif "path-key-test: caret-left" in line:
                keys([("Left", 1), ("Left", 0)])
            elif "path-key-test: caret-right" in line:
                keys([("Right", 1), ("Right", 0)])
        if process.wait(timeout=5) != 0 or not clicked:
            raise RuntimeError("Path click test failed")
    finally:
        if process.poll() is None:
            process.terminate()
            process.wait(timeout=5)


if __name__ == "__main__":
    main()
