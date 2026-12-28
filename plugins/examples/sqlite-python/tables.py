"""The tables of an SQLite database for the viewer of lcmd. Copy lcmd_plugin.py
(plugins/python) into the folder of the plugin."""

import os
import pathlib
import shutil
import sqlite3
import tempfile

import lcmd_plugin

# A database without a path (in an archive) is copied, up to this size.
LIMIT = 256 * 1024 * 1024


def tables(path, request):
    """A row for each table: name, rows, columns."""
    # Read only, and nothing is written next to the file.
    uri = pathlib.Path(path).resolve().as_uri() + "?mode=ro&immutable=1"
    database = sqlite3.connect(uri, uri=True)

    def alive():
        # Counting can take long: tell lcmd, and stop when it no longer asks.
        request.progress()
        return 0

    database.set_progress_handler(alive, 1000000)
    database.text_factory = lambda text: text.decode("utf-8", "replace")
    try:
        names = database.execute(
            "SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name"
        ).fetchall()
        for (name,) in names:
            request.check_cancelled()
            quoted = '"%s"' % name.replace('"', '""')
            try:
                (count,) = database.execute("SELECT count(*) FROM " + quoted).fetchone()
                columns = database.execute("PRAGMA table_info(%s)" % quoted).fetchall()
            except sqlite3.Error:
                yield name, "?", ""
            else:
                yield name, count, ", ".join(column[1] for column in columns)
    finally:
        database.close()


class Tables(lcmd_plugin.ViewerPlugin):
    id = "org.example.sqlite"
    version = "1.0"

    def show(self, file):
        path = file.path
        with tempfile.TemporaryDirectory() as folder:
            if path is None:
                if file.size > LIMIT:
                    raise lcmd_plugin.Error("invalid_data", "the database is too large")
                path = os.path.join(folder, "database")
                with file.open() as source, open(path, "wb") as copy:
                    shutil.copyfileobj(source, copy)
            try:
                found = list(tables(path, file.request))
            except sqlite3.Error as error:
                raise lcmd_plugin.Error("invalid_data", str(error))
        return lcmd_plugin.table(["Table", "Rows", "Columns"], found)


lcmd_plugin.serve(Tables())
