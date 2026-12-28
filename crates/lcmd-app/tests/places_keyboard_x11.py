#!/usr/bin/env python3
"""Smoke test of the Places menu's keyboard behaviour after a real pointer click.

Two modes:

  places_keyboard_x11.py click PID X Y [COUNT]
      Click (XTEST, button 1) at window coordinates X,Y of the top-level window
      owned by PID. Used by the GUI tests in places/tests/places_tests.rs, which cannot
      produce a genuine pointer event themselves.

  places_keyboard_x11.py [TEST_EXECUTABLE]
      Run the ignored Places keyboard GUI tests (each in its own process, on
      the current $DISPLAY). They open the Places menu and the history menu
      with a real pointer click on the button (through the `click` mode
      above), then press arrow keys, Tab, Escape and so on through XTEST,
      asserting focus and the visible focus ring after every step. Without an
      argument `cargo test -p lcmd-app` is used; otherwise the argument is the
      test executable (run with its cwd in crates/lcmd-app).
"""
import ctypes
import ctypes.util
import subprocess
import sys
import time

TESTS = [
    "places_tests::places_open_by_click_focuses_a_row_and_arrows_move_it",
    "places_tests::places_reopen_and_escape_keep_focus_working",
    "places_tests::places_async_rebuild_keeps_focus_on_the_equivalent_row",
    "places_tests::places_rows_activate_by_single_and_double_click",
    "places_tests::history_popup_opened_by_click_has_focus_and_ring",
]


def xlib():
    x = ctypes.CDLL(ctypes.util.find_library("X11"))
    xtst = ctypes.CDLL(ctypes.util.find_library("Xtst"))
    x.XOpenDisplay.restype = ctypes.c_void_p
    x.XDefaultRootWindow.restype = ctypes.c_ulong
    x.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
    x.XInternAtom.restype = ctypes.c_ulong
    x.XInternAtom.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int]
    x.XQueryTree.argtypes = [
        ctypes.c_void_p, ctypes.c_ulong, ctypes.POINTER(ctypes.c_ulong),
        ctypes.POINTER(ctypes.c_ulong), ctypes.POINTER(ctypes.POINTER(ctypes.c_ulong)),
        ctypes.POINTER(ctypes.c_uint)]
    x.XGetWindowProperty.argtypes = [
        ctypes.c_void_p, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_long, ctypes.c_long,
        ctypes.c_int, ctypes.c_ulong, ctypes.POINTER(ctypes.c_ulong),
        ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_ulong),
        ctypes.POINTER(ctypes.c_ulong), ctypes.POINTER(ctypes.POINTER(ctypes.c_ubyte))]
    x.XTranslateCoordinates.argtypes = [
        ctypes.c_void_p, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_int, ctypes.c_int,
        ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_int),
        ctypes.POINTER(ctypes.c_ulong)]
    x.XGetGeometry.argtypes = [
        ctypes.c_void_p, ctypes.c_ulong, ctypes.POINTER(ctypes.c_ulong),
        ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_int),
        ctypes.POINTER(ctypes.c_uint), ctypes.POINTER(ctypes.c_uint),
        ctypes.POINTER(ctypes.c_uint), ctypes.POINTER(ctypes.c_uint)]
    x.XSetInputFocus.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_ulong]
    x.XSync.argtypes = [ctypes.c_void_p, ctypes.c_int]
    x.XFlush.argtypes = [ctypes.c_void_p]
    x.XFree.argtypes = [ctypes.c_void_p]
    x.XCloseDisplay.argtypes = [ctypes.c_void_p]
    xtst.XTestFakeMotionEvent.argtypes = [
        ctypes.c_void_p, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_ulong]
    xtst.XTestFakeButtonEvent.argtypes = [
        ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong]
    return x, xtst


def find_window(x, display, pid):
    root = x.XDefaultRootWindow(display)
    atom = x.XInternAtom(display, b"_NET_WM_PID", 0)
    root_return, parent, count = ctypes.c_ulong(), ctypes.c_ulong(), ctypes.c_uint()
    children = ctypes.POINTER(ctypes.c_ulong)()
    if not x.XQueryTree(display, root, ctypes.byref(root_return), ctypes.byref(parent),
                        ctypes.byref(children), ctypes.byref(count)):
        raise RuntimeError("Cannot query X windows")
    target, best = None, 0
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
        # A popup surface of the process is a window of its own: take the
        # largest one, which is the main window.
        if window_pid == pid and width.value > 300 and height.value > 300:
            area = width.value * height.value
            if area > best:
                best, target = area, children[index]
    x.XFree(children)
    if target is None:
        raise RuntimeError("Test window not found")
    return root, target


def click(pid, x_pos, y_pos, count=1):
    x, xtst = xlib()
    display = x.XOpenDisplay(None)
    if not display:
        raise RuntimeError("Cannot open X display")
    root, target = find_window(x, ctypes.c_void_p(display), pid)
    display = ctypes.c_void_p(display)
    root_x, root_y, child = ctypes.c_int(), ctypes.c_int(), ctypes.c_ulong()
    x.XTranslateCoordinates(display, target, root, x_pos, y_pos,
                            ctypes.byref(root_x), ctypes.byref(root_y), ctypes.byref(child))
    x.XSetInputFocus(display, target, 1, 0)
    xtst.XTestFakeMotionEvent(display, -1, root_x.value, root_y.value, 0)
    x.XSync(display, 0)
    time.sleep(0.15)
    for index in range(count):
        if index:
            time.sleep(0.05)
        xtst.XTestFakeButtonEvent(display, 1, 1, 0)
        x.XSync(display, 0)
        time.sleep(0.08)
        xtst.XTestFakeButtonEvent(display, 1, 0, 0)
        x.XSync(display, 0)
    x.XFlush(display)
    x.XSync(display, 0)
    time.sleep(0.3)
    x.XCloseDisplay(display)


def run_test(command, name):
    """Run one ignored GUI test in its own process; it clicks through `click`."""
    args = ["--ignored", "--exact", "--test-threads=1", "--nocapture"]
    if command[0] == "cargo":
        full = command + [name, "--"] + args
    else:
        full = command + [name] + args
    result = subprocess.run(full, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                            text=True, timeout=180)
    print(result.stdout, file=sys.stderr)
    if result.returncode != 0:
        raise RuntimeError(f"{name} failed")
    print(f"ok: {name}")


def main():
    if len(sys.argv) in (5, 6) and sys.argv[1] == "click":
        click(*(int(argument) for argument in sys.argv[2:]))
        return
    command = [sys.argv[1]] if len(sys.argv) > 1 else [
        "cargo", "test", "-p", "lcmd-app", "--offline"]
    for name in TESTS:
        run_test(command, name)
    print("places keyboard smoke: ok")


if __name__ == "__main__":
    main()
