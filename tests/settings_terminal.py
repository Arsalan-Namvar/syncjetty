#!/usr/bin/env python3
"""Run with: python tests/settings_terminal.py /absolute/path/to/syncjetty."""
import json
import os
from pathlib import Path
import pty
import shutil
import subprocess
import sys
import tempfile
import time


def check(engine):
    with tempfile.TemporaryDirectory(prefix="sj-terminal-") as temporary:
        root = Path(temporary)
        runtime = root / "runtime"
        runtime.mkdir(mode=0o700)
        installed = root / "syncjetty"
        shutil.copy2(engine, installed)
        bundle = root / "syncjetty-workspace" / "syncjetty-workspace"
        bundle.parent.mkdir()
        bundle.write_text("""#!/usr/bin/env python3
import json, os, socket, sys, time
from pathlib import Path
root = Path(__file__).parent.parent
receipt = sys.argv[sys.argv.index('--route-receipt') + 1]
with socket.socket(socket.AF_UNIX) as connection:
    connection.connect(receipt)
    connection.sendall(b'ok')
os.set_blocking(0, False)
assert os.read(0, 1) == b'', 'Workspace stdin is not detached'
deadline = time.monotonic() + 8
while not (root / 'terminal-closed').exists():
    if time.monotonic() >= deadline:
        sys.exit('Terminal closure was not signalled')
    time.sleep(0.01)
result = {}
for descriptor in (1, 2):
    try:
        os.write(descriptor, (root.name + ': diagnostic-' + str(descriptor) + '\\n').encode())
        result[descriptor] = 'ok'
    except OSError as error:
        result[descriptor] = error.errno
(root / 'result.partial').write_text(json.dumps(result))
(root / 'result.partial').replace(root / 'result.json')
""")
        bundle.chmod(0o700)
        master, slave = pty.openpty()
        try:
            launch = subprocess.run(
                [installed, "settings"], stdin=slave, stdout=slave, stderr=slave,
                env={**os.environ, "XDG_RUNTIME_DIR": str(runtime)}, timeout=5,
            )
            assert launch.returncode == 0, f"Navigation failed: {launch.returncode}"
        finally:
            os.close(slave)
            os.close(master)
        (root / "terminal-closed").touch()
        deadline = time.monotonic() + 5
        result = root / "result.json"
        while not result.exists() and time.monotonic() < deadline:
            time.sleep(0.01)
        assert result.exists(), "Workspace did not finish diagnostic writes"
        observed = json.loads(result.read_text())
        assert observed == {"1": "ok", "2": "ok"}, f"Closed-terminal diagnostic writes: {observed}"
        # Journal ingestion is asynchronous; wait only for these exact messages.
        while time.monotonic() < deadline:
            journal = subprocess.run(
                ["journalctl", "--user", "-t", "syncjetty-workspace", "--since", "-1min", "-o", "cat", "--no-pager"],
                capture_output=True, text=True, check=True, timeout=2,
            ).stdout
            if all(f"{root.name}: diagnostic-{descriptor}" in journal for descriptor in (1, 2)):
                break
            time.sleep(0.05)
        else:
            raise AssertionError("Workspace diagnostics missing from journal")
        print("PASS: navigation acknowledged; stdout/stderr survive closed PTY and reach the user journal")


if __name__ == "__main__":
    check(Path(sys.argv[1]).resolve(strict=True))
