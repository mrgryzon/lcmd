"""Unit tests of the forms in plugins/python/lcmd_plugin.py. The test `tests/forms.rs`
copies the helper next to this file and runs it."""

import io
import json
import struct
import unittest

import lcmd_plugin


def messages(output):
    """The messages written to lcmd."""
    data, found = output.getvalue(), []
    while data:
        length, kind, number = struct.unpack("<IBI", data[:9])
        if kind == 1:
            found.append((number, json.loads(data[9 : 9 + length])))
        data = data[9 + length :]
    return found


class Recorder(lcmd_plugin.Plugin):
    """Keeps what a request has; overrides start() as a plugin may."""

    id, version = "test.recorder", "1"

    def start(self, hello):
        self.language = hello["language"]

    def call(self, request, method, params):
        self.seen = (request.features, request.settings)
        if method == "test.fail":
            raise lcmd_plugin.Error("unavailable", "No such server.", field="host")
        return None


def request(features=()):
    """A request whose questions are kept in `asked` instead of being sent."""
    link = lcmd_plugin._Link(Recorder(), io.BytesIO(), io.BytesIO())
    link.features = features
    made = lcmd_plugin.Request(link, 7)
    made.asked = []

    def ask(method, params, chunks):
        made.asked.append((method, params))
        return {"password": "secret", "values": {"edge": 5}}

    made._ask = ask
    return made


class Forms(unittest.TestCase):
    NEW = [{"field": "proxy"}, {"setting": "api_key"}, {"of": "folder"},
           {"of": "folder", "field": "proxy"}]

    def test_without_the_feature_nothing_new_is_sent(self):
        old = request()
        calls = [lambda new=new: old.password(**new) for new in self.NEW]
        calls.append(lambda: old.form("key", []))
        for call in calls:
            with self.assertRaises(lcmd_plugin.Error) as raised:
                call()
            self.assertEqual(raised.exception.code, "unsupported")
        self.assertEqual(old.asked, [])

    def test_what_a_plugin_did_before_stays(self):
        old = request()
        self.assertEqual(old.password(), "secret")
        self.assertEqual(old.password("Proxy", True, "proxy"), "secret")
        self.assertEqual(old.asked, [
            ("password", {"wrong": False}),
            ("password", {"wrong": True, "key": "proxy", "prompt": "Proxy"}),
        ])

    def test_with_the_feature(self):
        new = request(("forms",))
        for params in self.NEW:
            self.assertEqual(new.password(**params), "secret")
        self.assertEqual(
            [params for _, params in new.asked], [dict(wrong=False, **p) for p in self.NEW]
        )
        new.asked.clear()
        fields = [{"key": "edge", "type": "number", "label": "Edge"}]
        self.assertEqual(new.form("resize", fields), {"edge": 5})
        new.form("resize", fields, text="t", ok="Go", groups=[], values={"edge": 2},
                 errors={"edge": "Too small."})
        self.assertEqual(new.asked, [
            ("form", {"key": "resize", "fields": fields}),
            ("form", {"key": "resize", "fields": fields, "text": "t", "ok": "Go",
                      "groups": [], "values": {"edge": 2}, "errors": {"edge": "Too small."}}),
        ])

    def test_the_handshake_and_the_settings_of_a_request(self):
        plugin, output = Recorder(), io.BytesIO()
        link = lcmd_plugin._Link(plugin, io.BytesIO(), output)
        hello = {"protocols": [1], "language": "pl", "features": ["forms"]}
        self.assertTrue(link.greet(1, {"method": "hello", "params": hello}))
        for number, method, params in [
            (2, "test.x", {"settings": {"limit": 5}}),
            (3, "test.x", {}),
            (4, "test.fail", {}),
        ]:
            made = link.requests[number] = lcmd_plugin.Request(link, number)
            link.serve(made, method, params)
            if number == 2:
                self.assertEqual(plugin.seen, (("forms",), {"limit": 5}))
        self.assertEqual(plugin.seen, (("forms",), {}))
        self.assertEqual(
            messages(output)[-1],
            (4, {"type": "error", "code": "unavailable", "message": "No such server.",
                 "field": "host"}),
        )


if __name__ == "__main__":
    unittest.main()
