"""Credential-free checks through the resumable acceptance CLI."""
import fcntl
import hashlib
import json
import os
from pathlib import Path
import pty
import select
import struct
import subprocess
import sys
import tempfile
import time
import termios
import unittest

HARNESS = Path(__file__).resolve().parents[2] / "scripts" / "live_acceptance.py"


class LiveAcceptanceTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="sj-test-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.session = self.root / "run"
        self.binary = self.root / "status-adapter"
        self.binary.write_text("#!/usr/bin/env python3\nimport json\nprint(json.dumps({'accounts': [], 'authorizing': False, 'notice': None, 'notifications': {'status': '', 'problems': []}}))\n")
        self.binary.chmod(0o700)

    def cli(self, *args):
        # These private daemon/process tests do not exercise desktop surfaces.
        env = dict(os.environ)
        env.pop("DBUS_SESSION_BUS_ADDRESS", None)
        env.pop("DBUS_STARTER_ADDRESS", None)
        return subprocess.run([sys.executable, str(HARNESS), "--session", str(self.session), *args],
                              capture_output=True, text=True, timeout=5, env=env)

    def init(self):
        result = self.cli("init", "--binary", str(self.binary), "--kind", "controlled-adapter")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_session_resumes_privately_without_touching_normal_state(self):
        normal = self.root / "normal"
        normal.mkdir()
        sentinel = normal / "keep"
        sentinel.write_text("normal user state")
        self.init()
        self.assertEqual(self.session.stat().st_mode & 0o777, 0o700)
        before = json.loads((self.session / "session.json").read_text())
        resumed = self.cli("show")
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        self.assertEqual(json.loads(resumed.stdout)["id"], before["id"])
        self.assertEqual(sentinel.read_text(), "normal user state")
        self.assertNotEqual(self.cli("init", "--binary", str(self.binary), "--kind", "controlled-adapter").returncode, 0)
        self.assertEqual(json.loads((self.session / "session.json").read_text())["id"], before["id"])

    def approve(self):
        for name in ("original-account", "browser-consent"):
            result = self.cli("gate", name, "approved")
            self.assertEqual(result.returncode, 0, result.stderr)

    def test_bounded_wait_retains_raw_evidence_and_blocks_next_action_across_resume(self):
        self.init()
        expected = self.root / "expected.json"
        expected.write_text(json.dumps({"accounts": [], "authorizing": False, "notice": None, "notifications": {"status": "", "problems": []}}))
        original = self.binary.read_text()
        self.binary.write_text(original.replace("'authorizing': False", "'authorizing': True"))
        start = time.monotonic()
        result = self.cli("wait", "--name", "never-settles", "--checkpoint", str(expected), "--timeout", "0.15")
        self.assertNotEqual(result.returncode, 0)
        self.assertLess(time.monotonic() - start, 2)
        captures = list((self.session / "evidence").glob("*/*.status.json"))
        self.assertTrue(captures)
        self.assertEqual(json.loads(captures[0].read_text())["accounts"], [])
        self.approve()
        marker = self.root / "action"
        action = [sys.executable, "-c", "from pathlib import Path; import sys; Path(sys.argv[1]).touch()", str(marker)]
        self.assertNotEqual(self.cli("step", "--name", "later", "--checkpoint", str(expected), "--", *action).returncode, 0)
        self.assertFalse(marker.exists())
        self.assertEqual(self.cli("handle", "--disposition", "investigated").returncode, 0)
        self.binary.write_text(original)
        expected.write_text(json.dumps({"accounts": [], "authorizing": False, "notice": None, "notifications": {"status": "", "problems": []}}))
        self.assertEqual(self.cli("step", "--name", "reviewed", "--checkpoint", str(expected), "--", *action).returncode, 0)
        self.assertTrue(marker.exists())
        self.assertTrue(captures[0].exists())

    def test_checkpoint_mismatch_latches_and_declined_gate_never_runs_action(self):
        self.init()
        self.approve()
        expected = self.root / "expected.json"
        expected.write_text(json.dumps({"accounts": [], "authorizing": False, "notice": "old", "notifications": {"status": "", "problems": []}}))
        marker = self.root / "action"
        action = [sys.executable, "-c", "from pathlib import Path; import sys; Path(sys.argv[1]).touch()", str(marker)]
        result = self.cli("step", "--name", "mismatch", "--checkpoint", str(expected), "--", *action)
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(marker.exists())
        failure = json.loads(self.cli("show").stdout)["blocked"]
        self.assertEqual(self.cli("gate", "second-account", "declined").returncode, 0)
        self.assertNotEqual(self.cli("step", "--name", "later", "--checkpoint", str(expected), "--", *action).returncode, 0)
        self.assertEqual(json.loads(self.cli("show").stdout)["blocked"], failure)
        self.assertEqual(self.cli("handle", "--disposition", "untested").returncode, 0)
        expected.write_text(json.dumps({"accounts": [], "authorizing": False, "notice": None, "notifications": {"status": "", "problems": []}}))
        self.assertNotEqual(self.cli("step", "--name", "second", "--requires", "second-account", "--checkpoint", str(expected), "--", *action).returncode, 0)
        self.assertFalse(marker.exists())
        self.assertIn('"outcome": "untested"', self.cli("show").stdout)

    def test_harness_opens_actual_tui_and_retains_owned_daemon_after_quit(self):
        binary = os.environ.get("SYNCJETTY_ACCEPTANCE_BINARY")
        if not binary:
            self.skipTest("run through cargo acceptance_runner for the real TUI")
        self.binary = Path(binary)
        self.init()
        self.approve()
        master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 100, 0, 0))
        process = None
        try:
            self.assertEqual(self.cli("start", "--timeout", "2").returncode, 0)
            capture = self.cli("capture", "--name", "before-tui")
            self.assertEqual(capture.returncode, 0, capture.stderr)
            process = subprocess.Popen([sys.executable, str(HARNESS), "--session", str(self.session),
                                       "tui", "--name", "actual-navigation", "--checkpoint", capture.stdout.strip(),
                                       "--timeout", "3"], stdin=slave, stdout=slave, stderr=slave)
            screen = b""
            deadline = time.monotonic() + 2
            while b"No connected accounts" not in screen:
                if time.monotonic() >= deadline:
                    self.fail(f"actual harness TUI not visible: {screen!r}")
                if select.select([master], [], [], 0.05)[0]:
                    screen += os.read(master, 65536)
            os.write(master, b"q")
            self.assertEqual(process.wait(timeout=2), 0)
            self.assertEqual(self.cli("capture", "--name", "after-tui").returncode, 0)
            events = json.loads(self.cli("show").stdout)["events"]
            self.assertTrue(any(event["action"] == "tui-closed" for event in events))
            before = termios.tcgetattr(slave)
            process = subprocess.Popen([sys.executable, str(HARNESS), "--session", str(self.session),
                                       "tui", "--name", "timeout-navigation", "--checkpoint", capture.stdout.strip(),
                                       "--timeout", "0.3"], stdin=slave, stdout=slave, stderr=slave)
            self.assertNotEqual(process.wait(timeout=2), 0)
            self.assertEqual(termios.tcgetattr(slave), before)
            self.assertIsNotNone(json.loads(self.cli("show").stdout)["blocked"])
        finally:
            if process is not None and process.poll() is None:
                process.terminate()
                process.wait(timeout=2)
            self.cli("stop", "--timeout", "2")
            os.close(master)
            os.close(slave)

    def test_failed_fixture_verification_blocks_session_actions(self):
        self.init()
        self.approve()
        self.assertEqual(self.cli("gate", "upload", "approved").returncode, 0)
        scripts = HARNESS.parent
        fixture = self.session / "fixture"
        result = subprocess.run([sys.executable, str(scripts / "acceptance_fixture.py"),
                                 "create", "--directory", str(fixture)], capture_output=True, timeout=2)
        self.assertEqual(result.returncode, 0)
        snapshot = self.cli("capture", "--name", "empty-for-fixture").stdout.strip()
        result = self.cli("step", "--name", "fixture-missing", "--requires", "upload", "--checkpoint", snapshot,
                          "--", sys.executable, str(scripts / "acceptance_fixture.py"), "verify",
                          "--directory", str(fixture), "--snapshot", snapshot, "--account", "missing", "--folder", "missing")
        self.assertNotEqual(result.returncode, 0)
        self.assertIsNotNone(json.loads(self.cli("show").stdout)["blocked"])
        self.assertNotEqual(self.cli("capture", "--name", "cannot-continue").returncode, 0)

    def test_timed_out_shell_cannot_keep_issuing_actions(self):
        self.init()
        self.approve()
        snapshot = self.cli("capture", "--name", "before-shell").stdout.strip()
        marker = self.root / "late-action"
        child = "import time,sys; from pathlib import Path; time.sleep(.4); Path(sys.argv[1]).touch()"
        parent = "import subprocess,sys,time; subprocess.Popen([sys.executable,'-c',sys.argv[1],sys.argv[2]]); time.sleep(3)"
        result = self.cli("step", "--name", "timeout-shell", "--checkpoint", snapshot, "--timeout", "0.15",
                          "--", sys.executable, "-c", parent, child, str(marker))
        self.assertNotEqual(result.returncode, 0)
        time.sleep(0.45)
        self.assertFalse(marker.exists())

    def test_managed_real_daemon_restart_and_stop_leave_unrelated_process_alive(self):
        binary = os.environ.get("SYNCJETTY_ACCEPTANCE_BINARY")
        if not binary:
            self.skipTest("run through cargo acceptance_runner for the real daemon")
        self.binary = Path(binary)
        unrelated = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(20)"])
        def stop_unrelated():
            if unrelated.poll() is None:
                unrelated.terminate()
            unrelated.wait(timeout=2)
        self.addCleanup(stop_unrelated)
        self.init()
        try:
            result = self.cli("start", "--timeout", "2")
            self.assertEqual(result.returncode, 0, result.stderr)
            capture = self.cli("capture", "--name", "empty")
            self.assertEqual(capture.returncode, 0, capture.stderr)
            checkpoint = capture.stdout.strip()
            before = json.loads(self.cli("show").stdout)["processes"]["daemon"]
            restarted = self.cli("restart", "--name", "retained", "--checkpoint", checkpoint, "--timeout", "2")
            self.assertEqual(restarted.returncode, 0, restarted.stderr)
            after = json.loads(self.cli("show").stdout)["processes"]["daemon"]
            self.assertNotEqual(before, after)
            self.assertTrue(list((self.session / "state").rglob("metadata.sqlite3")))
        finally:
            stopped = self.cli("stop", "--timeout", "2")
            self.assertEqual(stopped.returncode, 0, stopped.stderr)
        self.assertIsNone(unrelated.poll())
        unrelated.terminate()

    def test_session_keyring_helper_uses_private_namespace_without_logging_secret(self):
        helper = self.root / "secret-tool"
        helper.write_text(f"#!{sys.executable}\nimport json,sys\nfrom pathlib import Path\nPath({str(self.root / 'attributes')!r}).write_text(json.dumps(sys.argv[1:]))\nsys.stdin.read()\n")
        helper.chmod(0o700)
        original = os.environ.get("PATH", "")
        os.environ["PATH"] = str(self.root) + os.pathsep + original
        try:
            self.init()
        finally:
            os.environ["PATH"] = original
        secret = "do-not-retain-this-token"
        result = subprocess.run([str(self.session / "bin" / "secret-tool"), "store", "application", "syncjetty", "account", "account-id"], input=secret, capture_output=True, text=True, timeout=2)
        self.assertEqual(result.returncode, 0, result.stderr)
        attrs = json.loads((self.root / "attributes").read_text())
        data = json.loads(self.cli("show").stdout)
        self.assertEqual(attrs[2], data["keyring_application"])
        self.assertNotEqual(attrs[2], "syncjetty")
        for file in self.session.rglob("*"):
            if file.is_file():
                self.assertNotIn(secret, file.read_text())


    def test_prepared_binary_tampering_blocks_execution_and_preserves_provenance(self):
        self.init()
        path = self.session / "session.json"
        data = json.loads(path.read_text())
        provenance = {"checkout": str(self.root), "revision": None, "dirty": None,
                      "sha256": hashlib.sha256(self.binary.read_bytes()).hexdigest()}
        data["provenance"] = provenance
        path.write_text(json.dumps(data))
        captured = self.cli("capture", "--name", "identified")
        self.assertEqual(captured.returncode, 0, captured.stderr)
        self.assertEqual(json.loads((Path(captured.stdout.strip()).parent / "provenance.json").read_text()), provenance)
        marker = self.root / "unexpected-execution"
        self.binary.write_text(f"#!{sys.executable}\nfrom pathlib import Path\nPath({str(marker)!r}).touch()\n")
        for command in (("capture", "--name", "replaced"), ("start", "--timeout", "0.2")):
            self.assertNotEqual(self.cli(*command).returncode, 0)
            self.assertEqual(self.cli("handle", "--disposition", "investigated").returncode, 0)
        self.assertFalse(marker.exists())

    def test_startup_accepts_status_slower_than_poll_interval(self):
        self.binary.write_text(f"#!{sys.executable}\nimport json,sys,time\nif sys.argv[1] == 'daemon':\n time.sleep(3)\nelse:\n time.sleep(0.35)\n print(json.dumps({{'accounts': [], 'authorizing': False, 'notice': None, 'notifications': {{'status': '', 'problems': []}}}}))\n")
        self.init()
        self.approve()
        try:
            result = self.cli("start", "--timeout", "1.5")
            self.assertEqual(result.returncode, 0, result.stderr)
        finally:
            self.assertEqual(self.cli("stop", "--timeout", "1").returncode, 0)

    def test_startup_failure_categories_do_not_retain_raw_output(self):
        for category, status in (("schema rejection", "print('secret-provider-response')"),
                                 ("nonzero status", "print('secret-provider-response'); sys.exit(3)"),
                                 ("transport unavailable", "time.sleep(2)"),
                                 ("daemon exited", "print('unused')"),
                                 ("daemon exited", "time.sleep(2)")):
            with self.subTest(category=category):
                self.session = self.root / (category.replace(" ", "-") + ("-hanging" if status == "time.sleep(2)" else ""))
                daemon = "time.sleep(0.1); sys.exit(1)" if category == "daemon exited" else "time.sleep(3)"
                self.binary.write_text(f"#!{sys.executable}\nimport sys,time\nif sys.argv[1] == 'daemon':\n print('Permission denied: secret-token', flush=True)\n {daemon}\nelse:\n {status}\n")
                self.init()
                try:
                    result = self.cli("start", "--timeout", "0.3")
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(category, result.stderr)
                    self.assertIn(str(self.session / "evidence"), result.stderr)
                    diagnostic = json.loads((self.session / "evidence/startup.json").read_text())
                    self.assertEqual(diagnostic["category"], category)
                finally:
                    self.assertEqual(self.cli("stop", "--timeout", "1").returncode, 0)
                log = self.session / "evidence/daemon.log"
                deadline = time.monotonic() + 1
                while not log.read_text() and time.monotonic() < deadline:
                    time.sleep(0.01)
                self.assertIn("permission denied", log.read_text())
                self.assertEqual(log.stat().st_mode & 0o777, 0o600)
                for evidence in (self.session / "evidence").iterdir():
                    self.assertNotIn("secret-token", evidence.read_text())
                    self.assertNotIn("secret-provider-response", evidence.read_text())

    def test_diagnostic_stream_is_bounded_and_redacts_partial_lines(self):
        result = subprocess.run([sys.executable, str(HARNESS), "--diagnostic-stream"],
                                input=b"secret-token" * 100000, capture_output=True, timeout=3)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertGreater(len(result.stdout), 0)
        self.assertLessEqual(len(result.stdout), 65536)
        self.assertNotIn(b"secret-token", result.stdout + result.stderr)


if __name__ == "__main__":
    unittest.main()
