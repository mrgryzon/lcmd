#!/usr/bin/env python3
"""Send real key events to $DISPLAY through XTEST (no xdotool needed).

Usage: send_keys_x11.py KEYSYM...   e.g. send_keys_x11.py Return Escape Alt_L+F1

Keyboard focus is given to the largest mapped top-level window first, because
the headless X server used by the GUI tests runs without a window manager.
With LCMD_KEYS_TITLE_PREFIX set, the largest window whose _NET_WM_NAME starts with
that prefix gets the keys instead (e.g. a separate viewer window).
"""
import os
import ctypes
import ctypes.util
import sys
import time

x11 = ctypes.CDLL(ctypes.util.find_library("X11"))
xtst = ctypes.CDLL(ctypes.util.find_library("Xtst"))
x11.XOpenDisplay.restype = ctypes.c_void_p
x11.XDefaultRootWindow.restype = ctypes.c_ulong
x11.XStringToKeysym.restype = ctypes.c_ulong
x11.XKeysymToKeycode.restype = ctypes.c_ubyte


class Attrs(ctypes.Structure):
    _fields_ = [(name, ctypes.c_int) for name in (
        "x", "y", "width", "height", "border_width", "depth")] + [
        ("visual", ctypes.c_void_p), ("root", ctypes.c_ulong),
        ("klass", ctypes.c_int), ("bit_gravity", ctypes.c_int),
        ("win_gravity", ctypes.c_int), ("backing_store", ctypes.c_int),
        ("backing_planes", ctypes.c_ulong), ("backing_pixel", ctypes.c_ulong),
        ("save_under", ctypes.c_int), ("colormap", ctypes.c_ulong),
        ("map_installed", ctypes.c_int), ("map_state", ctypes.c_int),
        ("all_event_masks", ctypes.c_long), ("your_event_mask", ctypes.c_long),
        ("do_not_propagate_mask", ctypes.c_long),
        ("override_redirect", ctypes.c_int), ("screen", ctypes.c_void_p)]


def main():
    display = x11.XOpenDisplay(None)
    if not display:
        sys.exit("cannot open DISPLAY")
    root = x11.XDefaultRootWindow(ctypes.c_void_p(display))
    root_return, parent, children, count = (
        ctypes.c_ulong(), ctypes.c_ulong(), ctypes.POINTER(ctypes.c_ulong)(),
        ctypes.c_uint())
    x11.XQueryTree(ctypes.c_void_p(display), ctypes.c_ulong(root),
                   ctypes.byref(root_return), ctypes.byref(parent),
                   ctypes.byref(children), ctypes.byref(count))
    prefix = os.environ.get("LCMD_KEYS_TITLE_PREFIX")
    name_atom = x11.XInternAtom(ctypes.c_void_p(display), b"_NET_WM_NAME", 0)
    utf8 = x11.XInternAtom(ctypes.c_void_p(display), b"UTF8_STRING", 0)

    def title_of(window):
        actual, fmt, items, after = (
            ctypes.c_ulong(), ctypes.c_int(), ctypes.c_ulong(), ctypes.c_ulong())
        data = ctypes.POINTER(ctypes.c_ubyte)()
        status = x11.XGetWindowProperty(
            ctypes.c_void_p(display), ctypes.c_ulong(window), ctypes.c_ulong(name_atom),
            0, 1024, 0, ctypes.c_ulong(utf8), ctypes.byref(actual), ctypes.byref(fmt),
            ctypes.byref(items), ctypes.byref(after), ctypes.byref(data))
        if status == 0 and items.value:
            return bytes(data[:items.value]).decode("utf-8", "replace")
        return ""

    best, area = None, 0
    for index in range(count.value):
        if prefix and not title_of(children[index]).startswith(prefix):
            continue
        attrs = Attrs()
        x11.XGetWindowAttributes(ctypes.c_void_p(display),
                                 ctypes.c_ulong(children[index]),
                                 ctypes.byref(attrs))
        if attrs.map_state == 2 and attrs.width * attrs.height > area:
            best, area = children[index], attrs.width * attrs.height
    if best is None:
        sys.exit("no mapped top-level window")
    x11.XSetInputFocus(ctypes.c_void_p(display), ctypes.c_ulong(best), 2, 0)
    x11.XSync(ctypes.c_void_p(display), 0)
    def keycode_of(name):
        keysym = x11.XStringToKeysym(name.encode())
        keycode = x11.XKeysymToKeycode(ctypes.c_void_p(display),
                                       ctypes.c_ulong(keysym))
        if not keycode:
            sys.exit(f"unknown key {name}")
        return keycode

    def fake(keycode, press):
        xtst.XTestFakeKeyEvent(ctypes.c_void_p(display), keycode, press, 0)
        x11.XSync(ctypes.c_void_p(display), 0)

    # "Alt_L+F1" holds the leading keys while the last one is tapped.
    for chord in sys.argv[1:]:
        codes = [keycode_of(name) for name in chord.split("+")]
        for code in codes:
            fake(code, 1)
        for code in reversed(codes):
            fake(code, 0)
        time.sleep(0.05)
    x11.XCloseDisplay(ctypes.c_void_p(display))


if __name__ == "__main__":
    main()
