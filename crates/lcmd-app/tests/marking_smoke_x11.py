#!/usr/bin/env python3
"""Exercise keyboard and mouse marking in an isolated X11 session."""

import os
from pathlib import Path
import subprocess
import tempfile


def main():
    binary = os.environ.get("LCMD_BINARY", "target/debug/lcmd")
    with tempfile.TemporaryDirectory(prefix="lcmd-marking-") as directory:
        root = Path(directory)
        files = root / "files"
        config = root / "config"
        files.mkdir()
        config.mkdir()
        for size, name in enumerate(
            ("alpha.txt", "beta.txt", "report.txt", "zeta.txt"), start=1
        ):
            (files / name).write_text("x" * size)
        subprocess.run(
            [
                binary,
                "--self-test",
                "--scenario",
                "marking",
                "--config-dir",
                str(config),
                "--left",
                str(files),
                "--right",
                str(files),
            ],
            check=True,
            timeout=30,
        )


if __name__ == "__main__":
    main()
