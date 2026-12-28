#!/usr/bin/env python3
"""Send real keyboard and mouse input to the windows of the GUI tests on Windows.

The counterpart of the *_x11.py scripts (XTEST) for the GUI tests of lcmd-app,
through SendInput. Only windows of the test process (LCMD_TEST_PID) receive it:
the largest visible titled top-level one, or with LCMD_KEYS_TITLE_PREFIX the largest
whose title starts with that prefix. The tests must run in an interactive
desktop session; a process started by ssh has none.

Usage:
  send_input_windows.py send_keys KEYSYM...          e.g. Return Alt_L+F1
  send_input_windows.py send_click X Y               pixels from the window's client origin
  send_input_windows.py send_wheel up|down COUNT [FRACTION_X FRACTION_Y]
  send_input_windows.py sync_selection X Y BUTTON [MODIFIER_KEYSYM...]
  send_input_windows.py places_click click PID X Y [COUNT]   (the PID is the window's owner)

Key names are X11 keysym names, as in the other scripts. The Windows logo key
is refused: the shell reserves its combinations.
"""
import ctypes
import os
import sys
import time
from ctypes import wintypes as wt

user32 = ctypes.WinDLL("user32", use_last_error=True)
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)

ULONG_PTR = ctypes.c_size_t
INPUT_MOUSE, INPUT_KEYBOARD = 0, 1
KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP = 0x1, 0x2
MOUSEEVENTF_MOVE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP = 0x1, 0x2, 0x4
MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP = 0x8, 0x10
MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP = 0x20, 0x40
MOUSEEVENTF_WHEEL, MOUSEEVENTF_ABSOLUTE = 0x800, 0x8000


class MOUSEINPUT(ctypes.Structure):
    _fields_ = [("dx", wt.LONG), ("dy", wt.LONG), ("mouseData", wt.DWORD),
                ("dwFlags", wt.DWORD), ("time", wt.DWORD), ("dwExtraInfo", ULONG_PTR)]


class KEYBDINPUT(ctypes.Structure):
    _fields_ = [("wVk", wt.WORD), ("wScan", wt.WORD), ("dwFlags", wt.DWORD),
                ("time", wt.DWORD), ("dwExtraInfo", ULONG_PTR)]


class HARDWAREINPUT(ctypes.Structure):
    _fields_ = [("uMsg", wt.DWORD), ("wParamL", wt.WORD), ("wParamH", wt.WORD)]


class INPUT(ctypes.Structure):
    class _U(ctypes.Union):
        _fields_ = [("mi", MOUSEINPUT), ("ki", KEYBDINPUT), ("hi", HARDWAREINPUT)]
    _anonymous_ = ("u",)
    _fields_ = [("type", wt.DWORD), ("u", _U)]


user32.SendInput.argtypes = [wt.UINT, ctypes.POINTER(INPUT), ctypes.c_int]
user32.SendInput.restype = wt.UINT
user32.GetWindowTextW.argtypes = [wt.HWND, wt.LPWSTR, ctypes.c_int]
user32.GetWindowThreadProcessId.argtypes = [wt.HWND, ctypes.POINTER(wt.DWORD)]
user32.GetWindowThreadProcessId.restype = wt.DWORD
user32.IsWindowVisible.argtypes = [wt.HWND]
user32.GetClientRect.argtypes = [wt.HWND, ctypes.POINTER(wt.RECT)]
user32.ClientToScreen.argtypes = [wt.HWND, ctypes.POINTER(wt.POINT)]
user32.SetForegroundWindow.argtypes = [wt.HWND]
user32.BringWindowToTop.argtypes = [wt.HWND]
user32.ShowWindow.argtypes = [wt.HWND, ctypes.c_int]
user32.IsIconic.argtypes = [wt.HWND]
user32.AttachThreadInput.argtypes = [wt.DWORD, wt.DWORD, wt.BOOL]
user32.GetForegroundWindow.restype = wt.HWND
user32.MapVirtualKeyW.argtypes = [wt.UINT, wt.UINT]
ENUM_PROC = ctypes.WINFUNCTYPE(wt.BOOL, wt.HWND, wt.LPARAM)
user32.EnumWindows.argtypes = [ENUM_PROC, wt.LPARAM]

# X11 keysym names to virtual-key codes; the flag marks "extended" keys.
KEYS = {
    "Return": (0x0D, False), "Escape": (0x1B, False), "Tab": (0x09, False),
    "space": (0x20, False), "BackSpace": (0x08, False), "Delete": (0x2E, True),
    "Insert": (0x2D, True), "Home": (0x24, True), "End": (0x23, True),
    "Page_Up": (0x21, True), "Page_Down": (0x22, True), "Left": (0x25, True),
    "Up": (0x26, True), "Right": (0x27, True), "Down": (0x28, True),
    "Menu": (0x5D, True), "Control_L": (0x11, False), "Shift_L": (0x10, False),
    "Alt_L": (0x12, False), "KP_Add": (0x6B, False), "KP_Subtract": (0x6D, False),
    "KP_Multiply": (0x6A, False), "KP_Divide": (0x6F, True), "period": (0xBE, False),
    "comma": (0xBC, False), "minus": (0xBD, False), "slash": (0xBF, False),
    "plus": (0xBB, False), "equal": (0xBB, False),
    "bracketleft": (0xDB, False), "bracketright": (0xDD, False),
    "backslash": (0xDC, False), "semicolon": (0xBA, False),
    "apostrophe": (0xDE, False), "grave": (0xC0, False),
}
# Symbols typed with Shift on a US layout: key name -> virtual-key code.
SHIFTED = {
    "asciicircum": 0x36, "asterisk": 0x38, "parenleft": 0x39, "parenright": 0x30,
    "dollar": 0x34, "underscore": 0xBD, "colon": 0xBA, "question": 0xBF,
    "braceleft": 0xDB, "braceright": 0xDD, "bar": 0xDC, "percent": 0x35,
    "quotedbl": 0xDE,
}
for number in range(1, 13):
    KEYS[f"F{number}"] = (0x6F + number, False)


def key_code(name):
    if name in ("Super_L", "Super_R"):
        sys.exit("the Windows logo key is reserved by the shell")
    if name in KEYS:
        return KEYS[name]
    if name in SHIFTED:
        return SHIFTED[name], False
    if len(name) == 1 and name.isalnum():
        return ord(name.upper()), False
    sys.exit(f"unknown key {name}")


def send(*inputs):
    array = (INPUT * len(inputs))(*inputs)
    if user32.SendInput(len(inputs), array, ctypes.sizeof(INPUT)) != len(inputs):
        sys.exit(f"SendInput failed: {ctypes.get_last_error()}")


def key_event(name, down):
    vk, extended = key_code(name)
    if name in SHIFTED and down:
        key_event("Shift_L", True)
    flags = (KEYEVENTF_EXTENDEDKEY if extended else 0) | (0 if down else KEYEVENTF_KEYUP)
    scan = user32.MapVirtualKeyW(vk, 0)
    send(INPUT(type=INPUT_KEYBOARD, ki=KEYBDINPUT(wVk=vk, wScan=scan, dwFlags=flags)))
    if name in SHIFTED and not down:
        key_event("Shift_L", False)


def title_of(hwnd):
    buffer = ctypes.create_unicode_buffer(512)
    user32.GetWindowTextW(hwnd, buffer, 512)
    return buffer.value


def client_rect(hwnd):
    rect = wt.RECT()
    user32.GetClientRect(hwnd, ctypes.byref(rect))
    origin = wt.POINT(0, 0)
    user32.ClientToScreen(hwnd, ctypes.byref(origin))
    return origin.x, origin.y, rect.right - rect.left, rect.bottom - rect.top


def find_window(pid=None, prefix=None, minimum=0):
    pid = pid or int(os.environ.get("LCMD_TEST_PID", "0"))
    prefix = prefix if prefix is not None else os.environ.get("LCMD_KEYS_TITLE_PREFIX")
    found = []

    def visit(hwnd, _):
        if not user32.IsWindowVisible(hwnd):
            return True
        owner = wt.DWORD()
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(owner))
        if pid and owner.value != pid:
            return True
        if prefix and not title_of(hwnd).startswith(prefix):
            return True
        x, y, width, height = client_rect(hwnd)
        if width >= minimum and height >= minimum and width * height > 0:
            # A popup of the process (a popover wider than the window, as
            # Places is on a small screen) has no title: the window with one
            # wins even when it is smaller.
            found.append((bool(title_of(hwnd)), width * height, hwnd))
        return True

    user32.EnumWindows(ENUM_PROC(visit), 0)
    if not found:
        sys.exit("no visible top-level window")
    return max(found)[2]


def focus(hwnd):
    """Makes `hwnd` the foreground window (sharing input state with the old one)."""
    if user32.IsIconic(hwnd):
        user32.ShowWindow(hwnd, 9)
    for _ in range(10):
        if user32.GetForegroundWindow() == hwnd:
            return
        current = user32.GetWindowThreadProcessId(user32.GetForegroundWindow(), None)
        mine = kernel32.GetCurrentThreadId()
        user32.AttachThreadInput(mine, current, True)
        user32.BringWindowToTop(hwnd)
        user32.SetForegroundWindow(hwnd)
        user32.AttachThreadInput(mine, current, False)
        time.sleep(0.05)
    print("warning: could not bring the window to the foreground", file=sys.stderr)
    if os.environ.get("LCMD_INPUT_DEBUG"):
        front = user32.GetForegroundWindow()
        owner = wt.DWORD()
        user32.GetWindowThreadProcessId(front, ctypes.byref(owner))
        print(f"foreground {front} '{title_of(front)}' of process {owner.value}; target {hwnd} "
              f"'{title_of(hwnd)}' enabled {user32.IsWindowEnabled(hwnd)} "
              f"iconic {user32.IsIconic(hwnd)} visible {user32.IsWindowVisible(hwnd)}",
              file=sys.stderr)


def move_to(x, y):
    width, height = user32.GetSystemMetrics(0), user32.GetSystemMetrics(1)
    send(INPUT(type=INPUT_MOUSE, mi=MOUSEINPUT(
        dx=int(x * 65535 / (width - 1)), dy=int(y * 65535 / (height - 1)),
        dwFlags=MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE)))


def button_events(button):
    return {1: (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
            2: (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
            3: (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP)}[button]


def click(hwnd, x, y, button=1, modifiers=(), count=1):
    ox, oy, _, _ = client_rect(hwnd)
    focus(hwnd)
    # A pointer that stays where it was gets no motion event, so GTK would keep
    # its old idea of the widget under it: approach the target from the side.
    move_to(ox + x + 6, oy + y + 6)
    time.sleep(0.05)
    move_to(ox + x, oy + y)
    time.sleep(0.15)
    if os.environ.get("LCMD_INPUT_DEBUG"):
        at = wt.POINT()
        user32.GetCursorPos(ctypes.byref(at))
        print(f"click {x},{y}: client origin {ox},{oy}, cursor {at.x},{at.y}, "
              f"window '{title_of(hwnd)}' {client_rect(hwnd)}, "
              f"screen {user32.GetSystemMetrics(0)}x{user32.GetSystemMetrics(1)}", file=sys.stderr)
    for name in modifiers:
        key_event(name, True)
    down, up = button_events(button)
    for index in range(count):
        if index:
            time.sleep(0.05)
        send(INPUT(type=INPUT_MOUSE, mi=MOUSEINPUT(dwFlags=down)))
        time.sleep(0.1)
        send(INPUT(type=INPUT_MOUSE, mi=MOUSEINPUT(dwFlags=up)))
    for name in reversed(modifiers):
        key_event(name, False)


def main():
    kind, args = sys.argv[1], sys.argv[2:]
    user32.SetProcessDPIAware()
    if kind == "send_keys":
        focus(find_window())
        for chord in args:
            names = chord.split("+")
            for name in names:
                key_event(name, True)
            for name in reversed(names):
                key_event(name, False)
            time.sleep(0.05)
    elif kind == "send_click":
        hwnd, x, y = find_window(), int(float(args[0])), int(float(args[1]))
        mode = args[2] if len(args) > 2 else "click"
        if mode in ("press", "move", "release"):
            # The steps of a drag: see send_click_x11.py.
            ox, oy, _, _ = client_rect(hwnd)
            focus(hwnd)
            move_to(ox + x, oy + y)
            time.sleep(0.1)
            if mode != "move":
                down, up = button_events(1)
                send(INPUT(type=INPUT_MOUSE, mi=MOUSEINPUT(
                    dwFlags=down if mode == "press" else up)))
        else:
            held = {"shift": ("Shift_L",), "control": ("Control_L",)}.get(mode, ())
            click(hwnd, x, y, button=3 if mode == "right" else 1, modifiers=held,
                  count={"double": 2, "triple": 3}.get(mode, 1))
    elif kind == "send_wheel":
        direction, count = args[0], int(args[1])
        fx = float(args[2]) if len(args) > 2 else 0.5
        fy = float(args[3]) if len(args) > 3 else 0.5
        hwnd = find_window()
        ox, oy, width, height = client_rect(hwnd)
        focus(hwnd)
        move_to(ox + int(width * fx), oy + int(height * fy))
        time.sleep(0.1)
        delta = 120 if direction == "up" else -120
        for _ in range(count):
            send(INPUT(type=INPUT_MOUSE, mi=MOUSEINPUT(
                mouseData=ctypes.c_ulong(delta).value, dwFlags=MOUSEEVENTF_WHEEL)))
            time.sleep(0.02)
    elif kind == "sync_selection":
        px, py, button = (int(float(value)) for value in args[:3])
        # The coordinates are relative to the Synchronize window, not to the
        # larger main window behind it (the X11 script takes the smaller of
        # the two big windows).
        click(find_window(minimum=500, prefix="Synchronize"), px, py, button, args[3:])
    elif kind == "places_click":
        # places_click click PID X Y [COUNT]
        click(find_window(pid=int(args[1])), int(args[2]), int(args[3]),
              count=int(args[4]) if len(args) > 4 else 1)
    else:
        sys.exit(f"unknown input kind {kind}")


if __name__ == "__main__":
    main()
