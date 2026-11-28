"""Credential-free checks across the acceptance runner's process interface."""
import fcntl
import json
import os
import pty
import select
import socket
import struct
from pathlib import Path
import subprocess
import sys
import tempfile
import termios
import threading
import time
import unittest


RUNNER = Path(__file__).resolve().parents[2] / "scripts" / "acceptance_step.py"
SNAPSHOT = {
    "accounts": [{"listings": [{"state": "Partial", "next_page": "page-2"}]}],
    "authorizing": False,
    "notice": None,
}


class AcceptanceStepTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.checkpoint = self.root / "checkpoint.json"
        self.checkpoint.write_text(json.dumps(SNAPSHOT))
        self.snapshot = self.root / "snapshot.json"
        self.snapshot.write_text(json.dumps(SNAPSHOT))
        self.events = self.root / "events"
        self.action = self.root / "keystrokes"
        # External process adapter for `syncjetty status`, not a real account/keyring.
        self.binary = self.root / "syncjetty"
        self.binary.write_text(
            f"#!{sys.executable}\n"
            "import os, pathlib, sys\n"
            "root = pathlib.Path(os.environ['ACCEPTANCE_FIXTURE'])\n"
            "assert sys.argv[1:] == ['status']\n"
            "with (root / 'events').open('a') as output: output.write('capture\\n')\n"
            "print((root / 'snapshot.json').read_text())\n"
            "if os.environ.get('FAIL_CAPTURE'):\n"
            "    print('original status failure', file=sys.stderr)\n"
            "    sys.exit(17)\n"
        )
        self.binary.chmod(0o700)

    def run_step(self, *, fail_capture=False, fail_action=False):
        action = (
            "import pathlib, sys; "
            "root = pathlib.Path(sys.argv[1]); "
            "(root / 'keystrokes').write_text('n'); "
            "output = (root / 'events').open('a'); "
            "output.write('action\\n'); output.close(); "
            + ("print('original action failure', file=sys.stderr); sys.exit(23)"
               if fail_action else "print('sent n')")
        )
        env = dict(os.environ, ACCEPTANCE_FIXTURE=str(self.root))
        env.pop("FAIL_CAPTURE", None)
        if fail_capture:
            env["FAIL_CAPTURE"] = "1"
        return subprocess.run(
            [sys.executable, str(RUNNER), "--name", "pagination checkpoint",
             "--syncjetty", str(self.binary), "--checkpoint", str(self.checkpoint),
             "--", sys.executable, "-c", action, str(self.root)],
            env=env, capture_output=True, text=True, check=False,
        )

    def test_failed_checkpoint_sends_no_later_keystroke(self):
        changed = json.loads(json.dumps(SNAPSHOT))
        changed["accounts"][0]["listings"][0]["next_page"] = "different-page-token"
        self.snapshot.write_text(json.dumps(changed))
        result = self.run_step()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("pagination checkpoint: assert", result.stderr)
        self.assertIn("different-page-token", result.stderr)
        self.assertFalse(self.action.exists())
        self.assertEqual(self.events.read_text(), "capture\n")

    def test_matching_settled_checkpoint_performs_action_after_capture(self):
        result = self.run_step()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.action.read_text(), "n")
        self.assertEqual(self.events.read_text(), "capture\naction\n")
        stages = [line for line in result.stderr.splitlines() if line.startswith("pagination checkpoint:")]
        self.assertEqual(stages, ["pagination checkpoint: capture", "pagination checkpoint: assert", "pagination checkpoint: action"])
        self.assertIn("sent n", result.stdout)

    def test_capture_subprocess_failure_preserves_output_and_stops_action(self):
        result = self.run_step(fail_capture=True)
        self.assertEqual(result.returncode, 17)
        self.assertIn("pagination checkpoint: capture failed", result.stderr)
        self.assertIn("original status failure", result.stderr)
        self.assertIn('"page-2"', result.stdout)
        self.assertFalse(self.action.exists())

    def test_action_subprocess_failure_is_not_a_success(self):
        result = self.run_step(fail_action=True)
        self.assertEqual(result.returncode, 23)
        self.assertIn("pagination checkpoint: action failed", result.stderr)
        self.assertIn("original action failure", result.stderr)
        self.assertEqual(self.action.read_text(), "n")

    def test_matching_but_loading_checkpoint_does_not_perform_action(self):
        loading = json.loads(json.dumps(SNAPSHOT))
        loading["accounts"][0]["listings"][0]["state"] = "Loading"
        self.snapshot.write_text(json.dumps(loading))
        self.checkpoint.write_text(json.dumps(loading))
        result = self.run_step()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("snapshot is not settled", result.stderr)
        self.assertFalse(self.action.exists())


class ActualTuiAcceptanceTests(unittest.TestCase):
    def test_failed_checkpoint_keeps_actual_tui_open_then_matching_checkpoint_quits(self):
        binary = os.environ["SYNCJETTY_ACCEPTANCE_BINARY"]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            runtime = root / "runtime"
            runtime.mkdir(mode=0o700)
            env = dict(os.environ, XDG_RUNTIME_DIR=str(runtime), XDG_STATE_HOME=str(root / "state"))
            daemon = subprocess.Popen([binary, "daemon"], env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
            master, slave = pty.openpty()
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 100, 0, 0))
            tui = None
            relay = socket.socket(socket.AF_UNIX)
            relay.bind(str(root / "keys.sock"))
            relay.listen(1)
            relay.settimeout(8)
            relay_errors = []

            def deliver_key():
                try:
                    connection, _ = relay.accept()
                    with connection:
                        os.write(master, connection.recv(1))
                except Exception as error:
                    relay_errors.append(error)

            try:
                deadline = time.monotonic() + 8
                while True:
                    status = subprocess.run([binary, "status"], env=env, capture_output=True, text=True, check=False)
                    if status.returncode == 0:
                        break
                    if daemon.poll() is not None or time.monotonic() > deadline:
                        self.fail(f"daemon did not start: {status.stderr}")
                    time.sleep(0.02)
                tui = subprocess.Popen([binary, "tui"], stdin=slave, stdout=slave, stderr=slave, env=env, start_new_session=True)
                os.close(slave)
                slave = None
                screen = b""
                deadline = time.monotonic() + 8
                while b"No connected accounts" not in screen:
                    if time.monotonic() > deadline:
                        self.fail(f"missing actual TUI: {screen!r}")
                    if select.select([master], [], [], 0.1)[0]:
                        screen += os.read(master, 65536)

                checkpoint = root / "checkpoint.json"
                checkpoint.write_text(json.dumps({"accounts": [], "authorizing": False, "notice": "unexpected notice"}))
                action = [sys.executable, "-c", "import socket, sys; s=socket.socket(socket.AF_UNIX); s.connect(sys.argv[1]); s.sendall(b'q'); s.close()", str(root / "keys.sock")]
                command = [sys.executable, str(RUNNER), "--name", "actual TUI checkpoint", "--syncjetty", binary, "--checkpoint", str(checkpoint), "--", *action]
                failed = subprocess.run(command, env=env, capture_output=True, text=True, check=False)
                self.assertNotEqual(failed.returncode, 0)
                self.assertIn("checkpoint comparison failed", failed.stderr)
                self.assertIsNone(tui.poll(), "failed comparison sent a quit key")
                self.assertFalse(select.select([relay], [], [], 0)[0], "failed comparison invoked key relay")

                checkpoint.write_text(status.stdout)
                thread = threading.Thread(target=deliver_key)
                thread.start()
                passed = subprocess.run(command, env=env, capture_output=True, text=True, check=False)
                thread.join(timeout=9)
                self.assertEqual(passed.returncode, 0, passed.stderr)
                self.assertEqual(relay_errors, [])
                self.assertEqual(tui.wait(timeout=8), 0)
                subprocess.run([binary, "status"], env=env, stdout=subprocess.PIPE, check=True)
            finally:
                relay.close()
                if tui is not None and tui.poll() is None:
                    tui.kill()
                    tui.wait(timeout=8)
                if slave is not None:
                    os.close(slave)
                os.close(master)
                daemon.terminate()
                daemon.wait(timeout=8)
                daemon.stdout.close()


if __name__ == "__main__":
    unittest.main()
