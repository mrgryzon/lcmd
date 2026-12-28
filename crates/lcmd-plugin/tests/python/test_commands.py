"""The plugin with commands that the tests start: each command does one thing,
also wrong ones."""

import os
import sys
import time

import lcmd_plugin


class Commands(lcmd_plugin.CommandPlugin):
    id = "test.commands"
    version = "1.0"

    def run(self, command):
        request = command.request
        name = command.id
        if name == "echo":
            # What lcmd said, as the text.
            lines = ["folder %s" % command.folder.get("path", command.folder["name"])]
            lines.append("other %s" % command.other_folder.get("path", "?"))
            lines.append("language %s" % command.language)
            for item in command.items:
                content = ""
                if not item.folder:
                    with item.open() as file:
                        content = file.read(100).decode("utf-8", "replace")
                lines.append(
                    "%s %s %s %s" % (item.name, item.folder, item.path, content)
                )
            return {"text": "\n".join(lines)}
        if name == "message":
            return {"message": "Done with %d" % len(command.items)}
        if name == "make":
            # A new folder next to the items, shown with a file in it selected.
            made = os.path.join(command.folder["path"], "made")
            os.makedirs(made, exist_ok=True)
            for file in ("a.txt", "wanted.txt"):
                with open(os.path.join(made, file), "w") as out:
                    out.write("x")
            return {"open": {"path": made}, "select": ["wanted.txt"]}
        if name == "texts":
            return {"message": "Texts: " + ", ".join(i.name for i in command.items)}
        if name == "fail":
            raise lcmd_plugin.Error("io", "The disk is on fire.")
        if name == "crash":
            sys.stderr.write("about to crash\n")
            sys.stderr.flush()
            os._exit(3)
        if name == "wait":
            done = 0
            while True:
                request.progress(done, 100, "Waiting %d" % done)
                done = min(done + 1, 50)
                time.sleep(0.02)
        if name == "password":
            password = request.password("Of the test")
            return {"message": "Got %s" % password}
        if name == "ask":
            choice = request.ask(
                "colour",
                "Which colour?",
                "",
                [{"id": "red", "label": "Red", "remember": True}],
            )
            return {"message": "Chose %s" % choice}
        if name == "lie":
            return {"open": {"path": "not/absolute"}}
        if name == "long":
            return {"message": "x" * 501}
        raise lcmd_plugin.Error("unknown_method", "unknown method")


lcmd_plugin.serve(Commands())
