#!/usr/bin/env python3
"""AT-SPI audit of the running app: names and a real keyboard (Tab) walk.

Complements the GTK-side audit (`a11y_audit_*` GUI tests), which cannot see
what a screen reader gets from the AT-SPI bus or how a real Tab key moves the
focus. Needs Python GI with Atspi, the AT-SPI registry daemon and XTEST.

    cargo build -p lcmd-app
    dbus-run-session -- xvfb-run -a env GSK_RENDERER=cairo \
        python3 crates/lcmd-app/tests/a11y_audit_x11.py

The form of a plugin's command is opened too, which needs `python3` for the
plugin.

LCMD_BINARY selects another binary (default target/debug/lcmd).
"""

import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi  # noqa: E402

HERE = Path(__file__).resolve().parent
PLUGIN = HERE.parent.parent / "lcmd-plugin" / "tests" / "python"
HELPER = HERE.parent.parent.parent / "plugins" / "python" / "lcmd_plugin.py"
PLUGIN_ID = "test.forms"
# Help, an error and a password: what the rows of a form have to say.
FORM = {
    "key": "audit",
    "fields": [
        {"key": "name", "type": "text", "label": "Name", "help": "Used for new files."},
        {"key": "format", "type": "choice", "label": "Format",
         "choices": [{"value": "a", "label": "Same as before"}]},
        {"key": "to", "type": "choices", "label": "Encrypt for",
         "choices": [{"value": "ann", "label": "Ann Example"}]},
        {"key": "sign", "type": "bool", "label": "Sign with my key"},
        {"key": "passphrase", "type": "secret", "label": "Passphrase"},
        {"key": "target", "type": "text", "browse": "folder", "label": "Save in"},
        {"key": "since", "type": "text", "format": "date", "label": "Since"},
        {"key": "note", "type": "text", "lines": 3, "label": "Note"},
    ],
    "errors": {"name": "This name is taken."},
}
NAMED_ROLES = {
    Atspi.Role.PUSH_BUTTON, Atspi.Role.TOGGLE_BUTTON, Atspi.Role.CHECK_BOX,
    Atspi.Role.RADIO_BUTTON, Atspi.Role.ENTRY, Atspi.Role.PASSWORD_TEXT,
    Atspi.Role.SPIN_BUTTON, Atspi.Role.COMBO_BOX, Atspi.Role.SLIDER,
    Atspi.Role.SWITCH, Atspi.Role.MENU_ITEM, Atspi.Role.PAGE_TAB,
}


def children(node):
    for index in range(node.get_child_count()):
        child = node.get_child_at_index(index)
        if child is not None:
            yield child


def walk(node):
    stack = [node]
    while stack:
        current = stack.pop()
        yield current
        stack.extend(children(current))


def find_application(pid):
    desktop = Atspi.get_desktop(0)
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        for child in children(desktop):
            if child.get_process_id() == pid:
                return child
        time.sleep(0.2)
    raise RuntimeError("the application is not in the AT-SPI tree")


def showing(node):
    return node.get_state_set().contains(Atspi.StateType.SHOWING)


def focused(application):
    for node in walk(application):
        if node.get_state_set().contains(Atspi.StateType.FOCUSED):
            return node
    return None


def unnamed(application):
    """Showing controls without an accessible name."""
    found = []
    for node in walk(application):
        if node.get_role() in NAMED_ROLES and showing(node):
            if not (node.get_name() or "").strip():
                found.append(node.get_role_name())
    return found


def keys(*names):
    subprocess.run([sys.executable, str(HERE / "send_keys_x11.py"), *names], check=True)
    time.sleep(0.4)


def tab_walk(application, label, steps=15, least=2):
    """Presses Tab and records what gets the focus; the focus must move
    through named controls and never get lost."""
    seen, lost = [], 0
    for _ in range(steps):
        keys("Tab")
        node = focused(application)
        if node is None:
            lost += 1
            continue
        item = (node.get_role_name(), node.get_name() or "")
        if item not in seen:
            seen.append(item)
    problems = []
    if len(seen) < least:
        problems.append(f"{label}: Tab reached only {len(seen)} controls: {seen}")
    if lost > steps // 2:
        problems.append(f"{label}: the focus was lost on {lost} of {steps} Tab presses")
    nameless = [role for role, name in seen if not name.strip() and role in
                {n.value_nick.replace('-', ' ') for n in NAMED_ROLES}]
    if nameless:
        problems.append(f"{label}: focused controls without a name: {nameless}")
    print(f"a11y-x11: {label}: Tab visited {len(seen)} controls", flush=True)
    return problems


def described_by(node):
    """The names of the objects that describe `node`."""
    names = []
    for relation in node.get_relation_set():
        if relation.get_relation_type() == Atspi.RelationType.DESCRIBED_BY:
            for index in range(relation.get_n_targets()):
                names.append(relation.get_target(index).get_name() or "")
    return names


def mask_hint(application):
    """The long hint of the copy dialog's mask field belongs to that field,
    so that it is read with it and not when the dialog opens."""
    for node in walk(application):
        if showing(node) and (node.get_name() or "").startswith("Only files matching"):
            if any("recursively" in name for name in described_by(node)):
                return []
    return ["copy dialog: the mask field is not described by its hint"]


PLUGIN_NAME = "Forms"


def install_plugin(work, config):
    """The test plugin of the forms, trusted and on, its command on
    Ctrl+Alt+G. Returns the environment it needs."""
    folder = work / "data" / "lcmd" / "plugins" / PLUGIN_ID
    folder.mkdir(parents=True)
    manifest = (PLUGIN / "forms.toml").read_text(encoding="utf-8")
    (folder / "plugin.toml").write_text(f'id = "{PLUGIN_ID}"\n{manifest}', encoding="utf-8")
    shutil.copy(PLUGIN / "forms_plugin.py", folder)
    shutil.copy(HELPER, folder)
    script = {"command.run": {"steps": [{"method": "form", "params": FORM}]}}
    (folder / "script.json").write_text(json.dumps(script), encoding="utf-8")
    (config / "machine.toml").write_text(
        f'[[plugins.trusted]]\nid = "{PLUGIN_ID}"\nfolder = "{folder}"\non = true\n'
        f'[[network.locations]]\nid = "a11y-mail"\nname = "Post"\n'
        f'uri = "lcmd-plugin://mail.{PLUGIN_ID}/a11y-mail"\ncredential = "stored"\n'
        '[network.locations.settings]\nserver = "mail.example.org"\nproxy = true\n'
        'proxy_host = "proxy.example.org"\n',
        encoding="utf-8")
    (config / "settings.toml").write_text(
        f'[keymap.bindings]\n"plugin.{PLUGIN_ID}.go" = ["<Control><Alt>g"]\n'
        '"help.preferences" = ["<Control><Alt>p"]\n'
        '"network.locations" = ["<Control><Alt>n"]\n',
        encoding="utf-8")
    return {"XDG_DATA_HOME": str(work / "data")}


def plugin_form(application):
    """What a screen reader gets of a plugin's form: every field named after
    its label, with its help, note and error, and the dialog naming the
    plugin."""
    keys("Control_L+Alt_L+g")
    time.sleep(2)
    problems, found = [], {}
    for node in walk(application):
        if not showing(node):
            continue
        name = node.get_name() or ""
        states = node.get_state_set()
        if node.get_role() in NAMED_ROLES | {Atspi.Role.TEXT, Atspi.Role.DIALOG} or \
                described_by(node):
            found.setdefault(name, []).append(
                (node.get_role_name(), described_by(node),
                 states.contains(Atspi.StateType.INVALID_ENTRY)))
    for name, what in found.items():
        print(f"a11y-x11: plugin form: {name!r}: {what}", flush=True)

    def expect(name, *texts, invalid=False):
        matches = found.get(name, [])
        if not any(all(text in " ".join(by) for text in texts) and wrong == invalid
                   for _, by, wrong in matches):
            problems.append(f"plugin form: {name!r} is not read with {texts}: {matches}")

    expect("Go", "Forms")
    expect("Name", "Used for new files.", "This name is taken.", invalid=True)
    expect("Passphrase", "Sent to the plugin")
    for label in ("Format", "Sign with my key", "Save in", "Since", "Note", "Ann Example"):
        if label not in found:
            problems.append(f"plugin form: nothing is named {label!r}")
    names = unnamed(application)
    if names:
        problems.append(f"plugin form: controls without a name: {names}")
    problems += tab_walk(application, "plugin form", steps=20, least=8)
    keys("Escape")
    return problems


def act(application, name, last=False):
    """Does the first (or last) action of a shown thing named `name`."""
    found = [node for node in walk(application)
             if (node.get_name() or "") == name and node.get_action_iface()
             and node.get_action_iface().get_n_actions() > 0]
    if not found:
        return False
    found[-1 if last else 0].get_action_iface().do_action(0)
    time.sleep(1.5)
    return True


def read_as(application, name, *texts):
    """Whether something shown is named `name` and described with `texts`."""
    for node in walk(application):
        if showing(node) and (node.get_name() or "") == name and \
                all(text in " ".join(described_by(node)) for text in texts):
            return True
    return False


def connection_form(application):
    """The form of a saved place of the plugin: every field named, the
    passwords read with where they go."""
    keys("Control_L+Alt_L+n")
    time.sleep(1.5)
    if not act(application, "Edit location (F2)"):
        keys("Escape")
        return ["connection form: no way to edit the location"]
    problems = []
    for label in ("Server", "Port", "Use a proxy", "Proxy"):
        if not any(showing(node) and (node.get_name() or "").startswith(label)
                   for node in walk(application)):
            problems.append(f"connection form: nothing is named {label!r}")
    for label in ("Password", "Password of the proxy"):
        if not read_as(application, label, "Sent to the plugin"):
            seen = [(node.get_role_name(), node.get_name(), described_by(node))
                    for node in walk(application)
                    if showing(node) and "assword" in (node.get_name() or "")]
            problems.append(f"connection form: {label!r} is not read with its note: {seen}")
    names = unnamed(application)
    if names:
        problems.append(f"connection form: controls without a name: {names}")
    problems += tab_walk(application, "connection form", steps=20, least=8)
    keys("Escape")
    keys("Escape")
    return problems


def tab_to(application, name, steps=12):
    """Presses Tab until something named `name` has the focus."""
    for _ in range(steps):
        node = focused(application)
        if node is not None and (node.get_name() or "").startswith(name):
            return True
        keys("Tab")
    return False


def plugin_settings(application):
    """The settings page of the plugin, opened with the keyboard: the search
    of Preferences finds the plugin's row by a label of its settings."""
    keys("Control_L+Alt_L+p")
    time.sleep(2)
    keys("l", "i", "m", "i", "t")
    time.sleep(1.5)
    opened = tab_to(application, PLUGIN_NAME)
    if opened:
        keys("Return")
        opened = tab_to(application, "Settings…")
    if not opened:
        node = focused(application)
        keys("Escape")
        keys("Escape")
        return [f"plugin settings: no way to open them, at {node and node.get_name()!r}"]
    keys("Return")
    time.sleep(1.5)
    problems = []
    for label, texts in (("Limit", ()), ("Folder", ()), ("Key", ("Sent to the plugin",))):
        if not read_as(application, label, *texts):
            problems.append(f"plugin settings: {label!r} is not read with {texts}")
    names = unnamed(application)
    if names:
        problems.append(f"plugin settings: controls without a name: {names}")
    problems += tab_walk(application, "plugin settings", steps=12, least=4)
    keys("Escape")
    keys("Escape")
    return problems


def conflict_walk(application):
    """One Tab stop per file row of the "already exists" question, the focus
    never lost, and the path of each file in the row's description."""
    keys("F5")
    time.sleep(1)
    keys("Return")
    time.sleep(1.5)
    problems, stops = [], []
    for _ in range(20):
        keys("Tab")
        node = focused(application)
        if node is None:
            problems.append("conflict dialog: Tab lost the focus")
            break
        stops.append((node.get_role_name(), node.get_name() or "",
                      " ".join(described_by(node))))
        if len(stops) > 1 and stops[-1] == stops[0]:
            stops.pop()
            break
    for role in ("Source", "Destination"):
        rows = [stop for stop in stops if stop[1] == role]
        if len(rows) != 1 or "a.txt" not in rows[0][2]:
            problems.append(f"conflict dialog: {role} row: {rows}")
    paths = [stop for stop in stops if "a.txt" in stop[1]]
    if paths:
        problems.append(f"conflict dialog: a path is a Tab stop of its own: {paths}")
    print(f"a11y-x11: conflict dialog: {len(stops)} Tab stops", flush=True)
    keys("Escape")
    return problems


def main():
    work = Path(tempfile.mkdtemp(prefix="lcmd-a11y-x11-"))
    problems = []
    process = bus = registry = None
    try:
        for side in ("left", "right"):
            (work / side).mkdir()
            for name in ("a.txt", "b.txt"):
                (work / side / name).write_text(name)
        config = work / "config"
        config.mkdir()
        env = os.environ.copy()
        env.update(GDK_BACKEND="x11", GTK_A11Y="atspi", GSK_RENDERER="cairo")
        env.pop("NO_AT_BRIDGE", None)
        env.update(install_plugin(work, config))
        bus = subprocess.Popen(
            ["dbus-daemon", "--session", "--nofork", "--print-address=1",
             f"--address=unix:path={work / 'atspi-bus'}"],
            stdout=subprocess.PIPE, text=True)
        address = bus.stdout.readline().strip()
        env["AT_SPI_BUS_ADDRESS"] = address
        os.environ["AT_SPI_BUS_ADDRESS"] = address
        registry = subprocess.Popen(["/usr/lib/at-spi2-registryd"], env=env)
        binary = os.environ.get("LCMD_BINARY", "target/debug/lcmd")
        process = subprocess.Popen(
            [binary, "--config-dir", str(config), "--left", str(work / "left"),
             "--right", str(work / "right")], env=env)
        Atspi.init()
        time.sleep(2)
        application = find_application(process.pid)
        time.sleep(1)

        names = unnamed(application)
        if names:
            problems.append(f"main window: controls without a name: {names}")
        # Tab in the panels switches the active panel (lcmd's own binding), so
        # the walk is for the dialogs only. Put the cursor on a file first.
        keys("Down")

        for label, chord in (("copy dialog", "F5"), ("new folder dialog", "F7"),
                             ("command palette", "Control_L+Shift_L+p")):
            keys(chord)
            time.sleep(1)
            names = unnamed(application)
            if names:
                problems.append(f"{label}: controls without a name: {names}")
            if label == "copy dialog":
                problems += mask_hint(application)
            problems += tab_walk(application, label, least=1 if label == "command palette" else 2)
            keys("Escape")
            keys("Escape")
        problems += plugin_form(application)
        problems += connection_form(application)
        problems += plugin_settings(application)
        # a.txt exists on both sides: copying it asks.
        problems += conflict_walk(application)
    finally:
        for child in (process, registry, bus):
            if child is not None:
                child.terminate()
                try:
                    child.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    child.kill()
        shutil.rmtree(work, ignore_errors=True)
    for problem in problems:
        print("a11y-x11: FAIL", problem, file=sys.stderr)
    print("a11y-x11:", "FAILED" if problems else "ok", flush=True)
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
