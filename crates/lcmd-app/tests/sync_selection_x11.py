#!/usr/bin/env python3
"""One real pointer click, with optional modifiers, for the GUI test
`sync_window::tests::selection_with_real_pointer_and_keys`, which runs this.

Usage: sync_selection_x11.py X Y BUTTON [MODIFIER_KEYSYM...]

X and Y are pixels relative to the Synchronize window (the smaller of the two
big top-level windows; there is no window manager), which also gets the keyboard
focus. send_click_x11.py cannot do this: it left-clicks the largest window.
"""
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


d = ctypes.c_void_p(x11.XOpenDisplay(None))
if not d:
    sys.exit("cannot open DISPLAY")
root = x11.XDefaultRootWindow(d)


def sync():
    x11.XSync(d, 0)


def sync_window():
    root_return, parent, children, count = (
        ctypes.c_ulong(), ctypes.c_ulong(), ctypes.POINTER(ctypes.c_ulong)(),
        ctypes.c_uint())
    x11.XQueryTree(d, ctypes.c_ulong(root), ctypes.byref(root_return),
                   ctypes.byref(parent), ctypes.byref(children), ctypes.byref(count))
    found = []
    for index in range(count.value):
        attrs = Attrs()
        x11.XGetWindowAttributes(d, ctypes.c_ulong(children[index]), ctypes.byref(attrs))
        if attrs.map_state == 2 and attrs.width >= 500 and attrs.height >= 500:
            found.append((attrs.width * attrs.height, children[index], attrs.x, attrs.y))
    found.sort()
    if not found:
        sys.exit("no sync window")
    return found[0]


def key(name):
    code = x11.XKeysymToKeycode(d, ctypes.c_ulong(x11.XStringToKeysym(name.encode())))
    if not code:
        sys.exit(f"unknown key {name}")
    return code


px, py, button = (int(float(value)) for value in sys.argv[1:4])
modifiers = [key(name) for name in sys.argv[4:]]
_, window, ox, oy = sync_window()
x11.XSetInputFocus(d, ctypes.c_ulong(window), 2, 0)
xtst.XTestFakeMotionEvent(d, -1, px + ox, py + oy, 0)
sync()
time.sleep(0.1)
for code in modifiers:
    xtst.XTestFakeKeyEvent(d, code, 1, 0)
xtst.XTestFakeButtonEvent(d, button, 1, 0)
xtst.XTestFakeButtonEvent(d, button, 0, 0)
for code in reversed(modifiers):
    xtst.XTestFakeKeyEvent(d, code, 0, 0)
sync()
x11.XCloseDisplay(d)
