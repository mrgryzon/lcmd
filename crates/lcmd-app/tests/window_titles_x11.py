#!/usr/bin/env python3
"""Print the _NET_WM_NAME of every mapped top-level window on $DISPLAY.

Usable as a module (`titles()`) or as a script. The headless X server used by
the GUI tests runs without a window manager, so there is no _NET_CLIENT_LIST;
the root window's children are queried directly.
"""
import ctypes
import ctypes.util

x11 = ctypes.CDLL(ctypes.util.find_library("X11"))
x11.XOpenDisplay.restype = ctypes.c_void_p
x11.XDefaultRootWindow.restype = ctypes.c_ulong
x11.XInternAtom.restype = ctypes.c_ulong


class _Attrs(ctypes.Structure):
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


def titles():
    display = ctypes.c_void_p(x11.XOpenDisplay(None))
    if not display:
        raise RuntimeError("cannot open DISPLAY")
    root = x11.XDefaultRootWindow(display)
    name_atom = x11.XInternAtom(display, b"_NET_WM_NAME", 0)
    utf8 = x11.XInternAtom(display, b"UTF8_STRING", 0)
    unused, parent, children, count = (
        ctypes.c_ulong(), ctypes.c_ulong(), ctypes.POINTER(ctypes.c_ulong)(),
        ctypes.c_uint())
    x11.XQueryTree(display, ctypes.c_ulong(root), ctypes.byref(unused),
                   ctypes.byref(parent), ctypes.byref(children),
                   ctypes.byref(count))
    found = []
    for index in range(count.value):
        window = ctypes.c_ulong(children[index])
        attrs = _Attrs()
        x11.XGetWindowAttributes(display, window, ctypes.byref(attrs))
        if attrs.map_state != 2:
            continue
        actual, fmt, items, after = (
            ctypes.c_ulong(), ctypes.c_int(), ctypes.c_ulong(), ctypes.c_ulong())
        data = ctypes.POINTER(ctypes.c_ubyte)()
        status = x11.XGetWindowProperty(
            display, window, ctypes.c_ulong(name_atom), 0, 1024, 0,
            ctypes.c_ulong(utf8), ctypes.byref(actual), ctypes.byref(fmt),
            ctypes.byref(items), ctypes.byref(after), ctypes.byref(data))
        if status == 0 and items.value:
            found.append(bytes(data[:items.value]).decode("utf-8", "replace"))
    x11.XCloseDisplay(display)
    return found


if __name__ == "__main__":
    for title in titles():
        print(title)
