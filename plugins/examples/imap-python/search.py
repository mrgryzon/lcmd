"""The command "Search on the server", and the folders that show what it found.

Such a folder exists only here: its name, such as
"%search text=invoice&since=2026-01-31&in=folder", holds the whole search, so
that it can be listed again after the plugin was stopped. No folder of the
server has such a name (see names.folder_name, which writes "%" as "%25").
The folder is only read.

What the user searches for comes from a form, or from the name of a folder that
anyone could have typed. It goes to the server as a literal: its bytes are
counted, never read as part of the command.

This file is part of lcmd (GPL-3.0-or-later).
"""

import datetime
import re
import urllib.parse

import lcmd_plugin

import names
from imap_link import ITEMS, checked

PREFIX = "%search "
_NAME = re.compile(r"%search text=([^&]+)&since=([0-9-]*)&in=(folder|all)\Z")
# The most messages of one search, the newest of each folder first.
MAX_FOUND = 1000
# The longest name lcmd takes for a folder, in bytes.
MAX_NAME = 1024
PIECE = 200
MONTHS = "Jan Feb Mar Apr May Jun Jul Aug Sep Oct Nov Dec".split()


def encode(text, since, where):
    text = urllib.parse.quote(text, safe=" @,:()'!+")
    return "%stext=%s&since=%s&in=%s" % (PREFIX, text, since, where)


def decode(name):
    """(text, date or None, "folder" or "all") of the name of a folder, or None."""
    found = _NAME.match(name)
    if not found:
        return None
    try:
        text = urllib.parse.unquote(found.group(1), errors="strict")
        since = datetime.date.fromisoformat(found.group(2)) if found.group(2) else None
    except ValueError:
        return None
    if "\0" in text:
        return None
    return text, since, found.group(3)


def refuse_changes(path):
    if any(decode(name) for name in path):
        raise lcmd_plugin.Error("unsupported", "The results of a search cannot be changed.")


def uids(connection, text, since, show_deleted):
    """The UIDs of the messages of the examined mailbox that have `text`."""
    criteria = [] if show_deleted else ["UNDELETED"]
    if since:
        criteria += ["SINCE", "%d-%s-%d" % (since.day, MONTHS[since.month - 1], since.year)]
    if not text.isascii():
        criteria = ["CHARSET", "UTF-8"] + criteria
    # imaplib sends it after the command, as "{length}" and then the bytes.
    connection.literal = text.encode("utf-8")
    try:
        data = checked(connection.uid("SEARCH", *criteria, "TEXT"))
    finally:
        connection.literal = None
    return sorted(int(uid) for uid in (data[0] or b"").split())


def run_search(files, request, session, folder, name):
    """{name of a message: (mailbox, UIDVALIDITY, UID, entry)}."""
    text, since, where = decode(name)
    tree = files.tree(session, folder)
    if folder and folder not in tree and folder not in session.folder_aliases:
        raise lcmd_plugin.Error("not_found", "There is no such mail folder.")
    if where == "all":
        paths = sorted(path for path in tree if path[: len(folder)] == folder)
    else:
        paths = [folder]
    found, taken = {}, set()
    for path in paths:
        mailbox = tree.get(path) or session.folder_aliases.get(path)
        room = MAX_FOUND - len(found)
        if not mailbox or not mailbox[1] or room <= 0:
            continue
        request.check_cancelled()
        index = files.examine(session, mailbox[0])[1]
        show_deleted = bool(session.settings.get("show_deleted"))
        wanted = uids(session.connection, text, since, show_deleted)[-room:]
        # Names as in a listing of their own, apart from that of the folder.
        listing = type(index)(index.validity)
        for first in range(0, len(wanted), PIECE):
            request.check_cancelled()
            piece = ",".join(map(str, wanted[first : first + PIECE]))
            files.add(session, listing, checked(session.connection.uid("FETCH", piece, ITEMS)))
        for uid, (_, message_name, entry) in sorted(listing.messages.items()):
            # The same message can be in several folders.
            message_name = names.numbered(message_name, taken)
            entry = dict(entry, name=message_name)
            found[message_name] = (mailbox[0], index.validity, uid, entry)
    session.searches[folder, name] = found
    return found


def results(files, request, session, folder, name):
    """run_search(), anew: a listing shows what is there now."""
    session.searches.pop((folder, name), None)
    return run_search(files, request, session, folder, name)


def message(files, request, session, folder, name, message_name):
    """(entry, (mailbox, UID)) of a message that a search found."""
    found = session.searches.get((folder, name))
    if found is None:  # The plugin was stopped since the folder was listed.
        found = run_search(files, request, session, folder, name)
    if message_name in found:
        mailbox, validity, uid, entry = found[message_name]
        if files.examine(session, mailbox)[1].validity == validity:
            return entry, (mailbox, uid)
    raise lcmd_plugin.Error("not_found", "There is no such message.")


def form_fields(session, at_root):
    text = {"key": "text", "type": "text", "label": "Search for", "required": True}
    if session.senders:
        text["suggest"] = sorted(session.senders)
    everywhere = {"value": "all", "label": "This folder and those inside"}
    # The root itself holds no messages.
    choices = [everywhere] if at_root else [{"value": "folder", "label": "This folder"}, everywhere]
    return [
        text,
        {"key": "in", "type": "choice", "label": "Look in", "choices": choices},
        {"key": "since", "type": "text", "format": "date", "label": "Since (optional)",
         "help": "Year-month-day, such as 2026-01-31"},
    ]


def command(files, command):
    """"Search on the server": asks what to look for and opens what was found."""
    request = command.request
    if "forms" not in request.features:
        raise lcmd_plugin.Error("unsupported", "Searching on the server needs lcmd 1.0.0-beta.3 or newer.")
    place = command.folder.get("place")
    if not place or place["scheme"] != "imap":
        raise lcmd_plugin.Error("unsupported", "Open a folder of an IMAP mailbox first.")
    connection = {"id": place["connection"], "settings": place["settings"]}
    target = lcmd_plugin.Target(request, {"scheme": "imap", "connection": connection,
                                          "path": place["path"]})
    folder = tuple(target.names)
    # From a result of a search, search its folder again.
    while folder and decode(folder[-1]):
        folder = folder[:-1]
    fields = form_fields(files.kept(target), not folder)
    values, errors = None, None
    while True:
        answers = request.form("search", fields, ok="Search", values=values, errors=errors)
        name = encode(answers["text"], answers.get("since", ""), answers["in"])
        if len(name.encode("utf-8")) <= MAX_NAME:
            break
        values, errors = answers, {"text": "This is too long."}
    with files.session(target, of_folder=True) as session:
        found = run_search(files, request, session, folder, name)
    if not found:
        return {"message": "No messages found."}
    path = "/" + "/".join(folder + (name,))
    opened = {"scheme": "imap", "connection": place["connection"], "path": path}
    return {"message": "Messages found: %d" % len(found), "open": {"place": opened}}
