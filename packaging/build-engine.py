#!/usr/bin/env python3
"""Build the package engine with publisher OAuth values; never emit the values."""
import json
import os
from pathlib import Path
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from dev_live import KEYS, private_read, validate


def main():
    try:
        if any(key in os.environ for key in KEYS):
            values = validate({key: os.environ[key] for key in KEYS if key in os.environ})
        else:
            config = Path(os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config")
            values = json.loads(private_read(config / "syncjetty" / "publisher.json"))
            if not isinstance(values, dict):
                raise ValueError("publisher configuration must be an object")
            values = validate(values)
    except (OSError, ValueError):
        print("Google sign-in requires publisher provisioning: supply both "
              "SYNCJETTY_GOOGLE_CLIENT_ID and SYNCJETTY_GOOGLE_CLIENT_SECRET, or an "
              "owner-private $XDG_CONFIG_HOME/syncjetty/publisher.json "
              "(default ~/.config/syncjetty/publisher.json). See docs/publisher-oauth.md. "
              "No package engine was built.", file=sys.stderr)
        return 1
    return subprocess.run(["cargo", "build", "--release", "--locked", "--bin", "syncjetty"],
                          env=dict(os.environ, **values)).returncode


if __name__ == "__main__":
    sys.exit(main())
