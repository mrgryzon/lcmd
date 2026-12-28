"""The viewer of the tests: in Python the plugin test.viewer, run by the tests of
the host and the GUI tests of lcmd.

A file whose name starts with "helper" is answered through lcmd_plugin.ViewerPlugin.
Every other file is a script in JSON of what to send, so that a test can say
anything, also what is wrong:

    partials  the partial results, in order
    data      text to send as data; hex: bytes; fill: that many bytes
    rows      [count, width]: a partial result with that many rows, in batches
    then      "crash", "hang" (deaf to cancel), "wait" (until cancelled) or "fail"
    reply     the result
    wait      seconds to sleep before the answer
"""

import json
import os
import sys
import time

import lcmd_plugin

RED = b"\xff\x00\x00\xff"


class Viewer(lcmd_plugin.ViewerPlugin):
    id = "test.viewer"
    version = "1.0"

    def picture(self, file, max_edge):
        with file.open() as data:
            width, height = json.loads(data.read() or b"[2, 2]")
        return lcmd_plugin.picture(width, height, RED * (width * height))

    def show(self, file):
        with file.open() as data:
            words = data.read().decode("utf-8").split()
        if file.name.endswith("table"):
            return lcmd_plugin.table(["Word", "Length"], ([w, len(w)] for w in words))
        if file.name.endswith("rows"):
            return lcmd_plugin.rows((w, len(w)) for w in words)
        if file.name.endswith("markdown"):
            return lcmd_plugin.markdown("# " + " ".join(words))
        return lcmd_plugin.text(("%s\n" % w for w in words), [[0, 0, 1, "keyword"]])

    def call(self, request, method, params):
        if params["source"]["name"].startswith("helper"):
            return super().call(request, method, params)
        file = lcmd_plugin.Subject(request, params)
        with file.open() as data:
            script = json.loads(data.read())
        time.sleep(script.get("wait", 0))
        then = script.get("then")
        for part in script.get("partials", ()):
            request.partial(part)
        if "data" in script:
            request.send(script["data"].encode("utf-8"))
        if "hex" in script:
            request.send(bytes.fromhex(script["hex"]))
        left = script.get("fill", 0)
        while left > 0:
            size = min(left, 256 * 1024)
            request.send(b"a" * size)
            left -= size
        if "rows" in script:
            count, width = script["rows"]
            for start in range(0, count, 500):
                numbers = range(start, min(start + 500, count))
                request.partial({"rows": [["%d" % n] * width for n in numbers]})
        if then == "crash":
            print("the file made me crash", file=sys.stderr, flush=True)
            os._exit(3)
        if then == "hang":
            time.sleep(3600)
        if then == "wait":
            while True:
                request.progress()
                time.sleep(0.02)
        if then == "fail":
            raise lcmd_plugin.Error("invalid_data", "not\x07 a picture")
        return script.get("reply", {})


lcmd_plugin.serve(Viewer())
