#!/usr/bin/env python3
"""Send real mouse-wheel events to $DISPLAY through XTEST.

Usage: send_wheel_x11.py up|down COUNT [FRACTION_X FRACTION_Y]

The pointer is moved to the given fraction (default the centre) of the largest
mapped top-level window first (button 4 = wheel up, button 5 = wheel down). With
LCMD_KEYS_TITLE_PREFIX set, the largest window whose _NET_WM_NAME starts with that
prefix is used instead (e.g. a separate viewer window).
"""
import ctypes
import ctypes.util
import os
import sys
import time

x11 = ctypes.CDLL(ctypes.util.find_library("X11"))
xtst = ctypes.CDLL(ctypes.util.find_library("Xtst"))
x11.XOpenDisplay.restype = ctypes.c_void_p
x11.XDefaultRootWindow.restype = ctypes.c_ulong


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
    direction, count = sys.argv[1], int(sys.argv[2])
    fx = float(sys.argv[3]) if len(sys.argv) > 3 else 0.5
    fy = float(sys.argv[4]) if len(sys.argv) > 4 else 0.5
    button = {"up": 4, "down": 5}[direction]
    display = ctypes.c_void_p(x11.XOpenDisplay(None))
    if not display:
        sys.exit("cannot open DISPLAY")
    root = x11.XDefaultRootWindow(display)
    root_return, parent, children, n = (
        ctypes.c_ulong(), ctypes.c_ulong(), ctypes.POINTER(ctypes.c_ulong)(),
        ctypes.c_uint())
    x11.XQueryTree(display, ctypes.c_ulong(root), ctypes.byref(root_return),
                   ctypes.byref(parent), ctypes.byref(children), ctypes.byref(n))
    prefix = os.environ.get("LCMD_KEYS_TITLE_PREFIX")
    name_atom = x11.XInternAtom(display, b"_NET_WM_NAME", 0)
    utf8 = x11.XInternAtom(display, b"UTF8_STRING", 0)

    def title_of(window):
        actual, fmt, items, after = (
            ctypes.c_ulong(), ctypes.c_int(), ctypes.c_ulong(), ctypes.c_ulong())
        data = ctypes.POINTER(ctypes.c_ubyte)()
        status = x11.XGetWindowProperty(
            display, ctypes.c_ulong(window), ctypes.c_ulong(name_atom), 0, 1024, 0,
            ctypes.c_ulong(utf8), ctypes.byref(actual), ctypes.byref(fmt),
            ctypes.byref(items), ctypes.byref(after), ctypes.byref(data))
        if status == 0 and items.value:
            return bytes(data[:items.value]).decode("utf-8", "replace")
        return ""

    best, best_attrs, area = None, None, 0
    for index in range(n.value):
        if prefix and not title_of(children[index]).startswith(prefix):
            continue
        attrs = Attrs()
        x11.XGetWindowAttributes(display, ctypes.c_ulong(children[index]),
                                 ctypes.byref(attrs))
        if attrs.map_state == 2 and attrs.width * attrs.height > area:
            best, best_attrs, area = children[index], attrs, attrs.width * attrs.height
    if best is None:
        sys.exit("no mapped top-level window")
    x = best_attrs.x + int(best_attrs.width * fx)
    y = best_attrs.y + int(best_attrs.height * fy)
    xtst.XTestFakeMotionEvent(display, -1, x, y, 0)
    x11.XSync(display, 0)
    time.sleep(0.1)
    for _ in range(count):
        xtst.XTestFakeButtonEvent(display, button, 1, 0)
        xtst.XTestFakeButtonEvent(display, button, 0, 0)
        x11.XSync(display, 0)
        time.sleep(0.05)
    x11.XCloseDisplay(display)


if __name__ == "__main__":
    main()
