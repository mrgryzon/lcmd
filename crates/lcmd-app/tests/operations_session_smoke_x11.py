#!/usr/bin/env python3
"""Verify automatic operations fixtures never replace a persisted session."""

import os
from pathlib import Path
import subprocess
import tempfile


def main():
    binary = os.environ.get("LCMD_BINARY", "target/debug/lcmd")
    with tempfile.TemporaryDirectory(prefix="lcmd-operations-session-") as directory:
        root = Path(directory)
        config = root / "config"
        left = root / "left"
        right = root / "right"
        left.mkdir()
        right.mkdir()
        env = os.environ.copy()
        env["LCMD_CONFIG_DIR"] = str(config)
        env["GTK_A11Y"] = "none"
        env["GSK_RENDERER"] = "cairo"
        subprocess.run([
            binary, "--self-test", "--scenario", "layout",
            "--left", str(left), "--right", str(right),
        ], env=env, check=True, timeout=45)
        session = config / "session.toml"
        original = session.read_bytes()
        for arguments in ([], ["--config-dir", str(config)], []):
            subprocess.run([
                binary, "--self-test", "--scenario", "operations", *arguments,
            ], env=env, check=True, timeout=45)
            if session.read_bytes() != original:
                raise RuntimeError("Automatic operations fixtures changed the saved session")
        session.unlink()
        subprocess.run([
            binary, "--self-test", "--scenario", "operations",
        ], env=env, check=True, timeout=45)
        if session.exists():
            raise RuntimeError("Automatic operations fixtures created a saved session")
        print("Operations smoke: existing session unchanged across 3 runs; "
              "absent session not created")


if __name__ == "__main__":
    main()
