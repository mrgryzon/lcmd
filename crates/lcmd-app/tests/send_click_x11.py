#!/usr/bin/env python3
"""Send a real left-button click to $DISPLAY through XTEST.

Usage: send_click_x11.py X Y [press|move|release|double|triple|shift|control|right|shift-right]

With "press" the button stays down, as after the start of a drag and drop;
"move" only moves the pointer (dragging while the button is down) and
"release" lets the button go. "double" and "triple" click that many times,
"shift" and "control" click with that key held, "right" clicks with the right
button and "shift-right" does both.

X and Y are pixels relative to the top-left corner of the largest mapped
top-level window (the headless X server of the GUI tests has no window manager).
"""
import ctypes
import ctypes.util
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
    px, py = int(float(sys.argv[1])), int(float(sys.argv[2]))
    display = ctypes.c_void_p(x11.XOpenDisplay(None))
    if not display:
        sys.exit("cannot open DISPLAY")
    root = x11.XDefaultRootWindow(display)
    root_return, parent, children, n = (
        ctypes.c_ulong(), ctypes.c_ulong(), ctypes.POINTER(ctypes.c_ulong)(),
        ctypes.c_uint())
    x11.XQueryTree(display, ctypes.c_ulong(root), ctypes.byref(root_return),
                   ctypes.byref(parent), ctypes.byref(children), ctypes.byref(n))
    best, best_attrs, area = None, None, 0
    for index in range(n.value):
        attrs = Attrs()
        x11.XGetWindowAttributes(display, ctypes.c_ulong(children[index]),
                                 ctypes.byref(attrs))
        if attrs.map_state == 2 and attrs.width * attrs.height > area:
            best, best_attrs, area = children[index], attrs, attrs.width * attrs.height
    if best is None:
        sys.exit("no mapped top-level window")
    xtst.XTestFakeMotionEvent(display, -1, best_attrs.x + px, best_attrs.y + py, 0)
    x11.XSync(display, 0)
    time.sleep(0.15)
    mode = sys.argv[3] if sys.argv[3:] else "click"
    held = 0
    keysym = {"shift": 0xFFE1, "shift-right": 0xFFE1, "control": 0xFFE3}.get(mode)  # Shift_L, Control_L
    if keysym:
        x11.XKeysymToKeycode.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
        held = x11.XKeysymToKeycode(display, keysym)
        xtst.XTestFakeKeyEvent(display, held, 1, 0)
        x11.XSync(display, 0)
        time.sleep(0.05)
    button = 3 if mode in ("right", "shift-right") else 1
    for _ in range({"double": 2, "triple": 3}.get(mode, 1)):
        if mode not in ("release", "move"):
            xtst.XTestFakeButtonEvent(display, button, 1, 0)
            x11.XSync(display, 0)
            time.sleep(0.05)
        if mode not in ("press", "move"):
            xtst.XTestFakeButtonEvent(display, button, 0, 0)
            x11.XSync(display, 0)
            time.sleep(0.05)
    if held:
        xtst.XTestFakeKeyEvent(display, held, 0, 0)
        x11.XSync(display, 0)
    time.sleep(0.05)
    x11.XCloseDisplay(display)


if __name__ == "__main__":
    main()
