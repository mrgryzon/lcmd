#!/usr/bin/env python3
"""Top allocation sites of a dhat-heap.json written by `tools/scroll-perf.sh
--alloc` (the scrolling phases only), by blocks, with the first frames of each
stack that belong to lcmd or its bindings.

Usage: tools/dhat-top.py [dhat-heap.json] [COUNT] [DEPTH]
"""
import json
import re
import sys

path = sys.argv[1] if len(sys.argv) > 1 else "/tmp/lcmd-perf-out/dhat-heap.json"
count = int(sys.argv[2]) if len(sys.argv) > 2 else 25
depth = int(sys.argv[3]) if len(sys.argv) > 3 else 5
data = json.load(open(path))
table = data["ftbl"]


def clean(frame):
    frame = re.sub(r"^0x[0-9a-f]+: ", "", frame)
    frame = re.sub(r"\[[0-9a-f]{12,}\]", "", frame)
    return frame[:110]


noise = ("dhat::", "alloc::", "__rust", "core::", "<alloc", "std::", "backtrace", "<dhat")
sites = {}
total = 0
for pp in data["pps"]:
    frames = [clean(table[i]) for i in pp["fs"]]
    useful = [f for f in frames if not f.startswith(noise) and "dhat" not in f]
    key = " <- ".join(useful[:depth])
    sites[key] = sites.get(key, 0) + pp["tbk"]
    total += pp["tbk"]
print(f"total blocks: {total}")
for key, blocks in sorted(sites.items(), key=lambda item: -item[1])[:count]:
    print(f"{blocks:9d} {100 * blocks / total:5.1f}%  {key}")
