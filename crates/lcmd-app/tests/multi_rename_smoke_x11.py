#!/usr/bin/env python3
"""Verify the GTK multi-rename workflow on an X11 display (e.g. xvfb-run -a)."""

import os
from pathlib import Path
import subprocess
import tempfile


def main():
    binary = os.environ.get("LCMD_BINARY", "target/debug/lcmd")
    screenshot = os.environ.get("LCMD_SMOKE_SCREENSHOT")
    with tempfile.TemporaryDirectory(prefix="lcmd-multi-rename-") as directory:
        root = Path(directory)
        files = root / "files"
        files.mkdir()
        originals = {
            f"source_{index}.txt": f"original contents {index}\n".encode()
            for index in range(1, 6)
        }
        for name, contents in originals.items():
            (files / name).write_bytes(contents)
        command = [
            binary, "--self-test", "--scenario", "multi-rename",
            "--config-dir", str(root / "config"),
            "--left", str(files), "--right", str(files),
        ]
        if screenshot:
            command.extend(["--screenshot", str(Path(screenshot).resolve())])
        subprocess.run(
            command, check=True, timeout=30,
            env={**os.environ, "GDK_BACKEND": "x11"},
        )
        # The scenario checks the file it collides with and removes it at the end.
        actual = {path.name: path.read_bytes() for path in files.iterdir()}
        if actual != originals:
            raise RuntimeError(f"Unexpected final files after Rename/Undo/collision: {actual!r}")
        if screenshot and (not Path(screenshot).is_file() or Path(screenshot).stat().st_size < 1000):
            raise RuntimeError("Missing or unusably small multi-rename screenshot")
        print("multi-rename-x11: final filenames/content verified; no staging leftovers")


if __name__ == "__main__":
    main()
