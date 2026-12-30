"""The plugin of plugin_forms.rs and of the GUI tests of forms. For each request it does what `script.json` next to
it says for the method: it asks lcmd for the `steps` and fails with `error`, if there
is one. What it got, and its environment, goes to `got.jsonl`: a file, since lcmd takes
passwords out of what a plugin says."""

import json
import os
import sys
import threading

import lcmd_plugin

HERE = os.path.dirname(os.path.abspath(__file__))
FIELD = []

plain_encode = lcmd_plugin._encode


def encode(body):
    if body.get("type") == "error" and FIELD:
        body = dict(body, field=FIELD.pop())
    return plain_encode(body)


lcmd_plugin._encode = encode


class Forms(lcmd_plugin.Plugin):
    id = os.path.basename(HERE)
    version = "1.0"
    provides = ("command", "filesystem")

    def call(self, request, method, params):
        with open(os.path.join(HERE, "script.json"), encoding="utf-8") as file:
            script = json.load(file).get(method, {})
        if "exit_after" in script:
            # As a plugin that ends while lcmd waits for the user.
            threading.Timer(script["exit_after"], os._exit, [1]).start()
        answers = []
        for step in script.get("steps", []):
            try:
                answers.append(request._ask(step["method"], step["params"], []))
            except lcmd_plugin.Error as error:
                answers.append({"error": error.code})
        got = {
            "method": method,
            "params": params,
            "answers": answers,
            "environment": [dict(os.environ), sys.argv],
        }
        with open(os.path.join(HERE, "got.jsonl"), "a", encoding="utf-8") as file:
            file.write(json.dumps(got) + "\n")
        if "error" in script:
            error = script["error"]
            FIELD[:] = [error["field"]] if "field" in error else []
            raise lcmd_plugin.Error(error["code"], error["message"])
        return {}


lcmd_plugin.serve(Forms())
