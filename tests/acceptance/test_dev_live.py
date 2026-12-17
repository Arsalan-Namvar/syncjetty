"""Credential-free regressions at the durable live-test command-line boundary."""
import hashlib
import json
import os
from pathlib import Path
import socket
import sqlite3
import subprocess
import sys
import tempfile
import unittest


REPO = Path(__file__).resolve().parents[2]
DEV = REPO / "scripts" / "dev_live.py"
LIVE = REPO / "scripts" / "live_acceptance.py"
CLIENT_ID = "fixture-client-id.apps.invalid"
CLIENT_SECRET = "fixture-secret with spaces # and = literal"
PUBLISHER = {
    "SYNCJETTY_GOOGLE_CLIENT_ID": CLIENT_ID,
    "SYNCJETTY_GOOGLE_CLIENT_SECRET": CLIENT_SECRET,
}
ADAPTER = f"""#!{sys.executable}
import json, sys, time
if sys.argv[1:] == ['daemon']:
    time.sleep(30)
else:
    print(json.dumps({{'accounts': [], 'authorizing': False, 'notice': None, 'notifications': {{'status': '', 'problems': []}}}}))
"""


class DevLiveTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="sj-dl-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.profile = self.root / "profile"
        self.publisher = self.root / "config" / "publisher.json"
        self.source = self.root / "source"
        self.run = self.profile / "run"
        self.bin = self.root / "tools"
        self.bin.mkdir(mode=0o700)
        self.adapter = self.bin / "adapter"
        self.adapter.write_text(ADAPTER)
        self.adapter.chmod(0o700)
        self.attributes = self.root / "attributes.json"
        helper = self.bin / "secret-tool"
        helper.write_text(f"#!{sys.executable}\nimport json, os, sys\n"
                          f"with os.fdopen(os.open({str(self.attributes)!r}, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), 'w') as f:\n"
                          "    json.dump(sys.argv[1:], f)\n"
                          "sys.stdin.read()\n")
        helper.chmod(0o700)
        self.env = os.environ.copy()
        self.env["PATH"] = str(self.bin) + os.pathsep + self.env.get("PATH", "")
        # Do not accidentally use the developer's configured publisher or credentials.
        for name in PUBLISHER:
            self.env.pop(name, None)
        self.env["XDG_CONFIG_HOME"] = str(self.root / "default-config")
        self.env["XDG_STATE_HOME"] = str(self.root / "default-state")
        self.env.pop("WAYLAND_DISPLAY", None)

    def command(self, script, *args, env=None):
        return subprocess.run([sys.executable, str(script), *map(str, args)],
                              env=self.env if env is None else env,
                              capture_output=True, text=True, timeout=5)

    def cli(self, *args):
        return self.command(DEV, "--profile", self.profile, "--publisher", self.publisher, *args)

    def live(self, session, *args):
        return self.command(LIVE, "--session", session, *args)

    def success(self, result):
        self.assertEqual(result.returncode, 0, result.stderr)
        return result

    def private_file(self, path, content):
        path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        path.write_text(content)
        path.chmod(0o600)
        return path

    def provision(self):
        source = self.private_file(self.root / "publisher.env",
                                  "# Literal values, not a shell program\n\n"
                                  f"export SYNCJETTY_GOOGLE_CLIENT_ID='{CLIENT_ID}'\n"
                                  f"SYNCJETTY_GOOGLE_CLIENT_SECRET='{CLIENT_SECRET}'\n")
        return self.cli("provision", "--from-env", source)

    def assert_no_credentials(self, result):
        for value in PUBLISHER.values():
            self.assertNotIn(value, result.stdout)
            self.assertNotIn(value, result.stderr)

    def initialize(self, kind="real-provider"):
        self.success(self.live(self.source, "init", "--binary", self.adapter, "--kind", kind))
        return json.loads(self.success(self.live(self.source, "show")).stdout)

    def show(self):
        return json.loads(self.success(self.cli("run", "show")).stdout)

    def fake_cargo(self, fail=False, checkout_artifacts=False):
        record = self.root / "cargo.json"
        cargo = self.bin / "cargo"
        cargo.write_text(
            f"#!{sys.executable}\nimport json, os, pathlib, sys\n"
            f"record = {{'argv': sys.argv[1:], 'cwd': str(pathlib.Path.cwd()), 'env': {{k: os.environ.get(k) for k in {list(PUBLISHER)!r}}}}}\n"
            f"with os.fdopen(os.open({str(record)!r}, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), 'w') as f:\n"
            "    json.dump(record, f)\n"
            + ("sys.exit(7)\n" if fail else
               "target = pathlib.Path(sys.argv[sys.argv.index('--target-dir') + 1])\n"
               f"assert target == pathlib.Path({str(self.profile / 'target')!r}) / __import__('hashlib').sha256(os.fsencode(pathlib.Path.cwd().resolve())).hexdigest()[:16]\n"
               "binary = target / os.environ.get('CARGO_BUILD_TARGET', '') / 'debug' / 'syncjetty'\n"
               "binary.parent.mkdir(parents=True, exist_ok=True)\n"
               + ("if not binary.exists():\n    binary.write_text((pathlib.Path.cwd() / 'artifact').read_text())\n" if checkout_artifacts else f"binary.write_text({ADAPTER!r})\n")
               + "binary.chmod(0o700)\n"
               "print(json.dumps({'reason': 'compiler-artifact', 'target': {'name': 'syncjetty'}, 'executable': str(binary)}))\n"))
        cargo.chmod(0o700)
        return record

    def test_provision_imports_only_literal_values_into_private_json(self):
        result = self.success(self.provision())
        self.assert_no_credentials(result)
        self.assertEqual(json.loads(self.publisher.read_text()), PUBLISHER)
        self.assertEqual(self.publisher.stat().st_mode & 0o777, 0o600)
        self.assertEqual(self.publisher.parent.stat().st_mode & 0o777, 0o700)
        self.assertFalse(self.run.exists())

    def test_provision_never_overwrites_existing_publisher(self):
        self.success(self.provision())
        before = self.publisher.read_bytes()
        result = self.provision()
        self.assertNotEqual(result.returncode, 0)
        self.assert_no_credentials(result)
        self.assertEqual(self.publisher.read_bytes(), before)

    def test_provision_rejects_unsafe_or_executable_input_without_side_effects(self):
        marker = self.root / "executed"
        good = (f"SYNCJETTY_GOOGLE_CLIENT_ID='{CLIENT_ID}'\n"
                f"SYNCJETTY_GOOGLE_CLIENT_SECRET='{CLIENT_SECRET}'\n")
        cases = {
            "symlink": good,
            "public": good,
            "command-substitution": good + f"OTHER=$(touch {marker})\n",
            "secret-substitution": f"SYNCJETTY_GOOGLE_CLIENT_ID='{CLIENT_ID}'\n"
                                   f"SYNCJETTY_GOOGLE_CLIENT_SECRET=\"$(touch {marker})\"\n",
            "backticks": f"SYNCJETTY_GOOGLE_CLIENT_ID='{CLIENT_ID}'\n"
                         f"SYNCJETTY_GOOGLE_CLIENT_SECRET=`touch {marker}`\n",
            "unknown": good + "UNRELATED_SETTING=ignored\n",
            "missing": f"SYNCJETTY_GOOGLE_CLIENT_ID='{CLIENT_ID}'\n",
            "empty": f"SYNCJETTY_GOOGLE_CLIENT_ID='{CLIENT_ID}'\nSYNCJETTY_GOOGLE_CLIENT_SECRET=''\n",
        }
        for name, content in cases.items():
            with self.subTest(name=name):
                source = self.private_file(self.root / (name + ".env"), content)
                if name == "public":
                    source.chmod(0o644)
                elif name == "symlink":
                    link = self.root / "linked.env"
                    link.symlink_to(source)
                    source = link
                result = self.cli("provision", "--from-env", source)
                self.assertNotEqual(result.returncode, 0)
                self.assert_no_credentials(result)
                self.assertFalse(marker.exists())
                self.assertFalse(self.publisher.exists())
                self.assertEqual(source.read_text(), content)

    def test_prepare_builds_privately_and_reuses_identity_without_permission(self):
        self.success(self.provision())
        record = self.fake_cargo()
        self.env["CARGO_BUILD_TARGET"] = "fixture-host-triple"
        prepared = self.success(self.cli("prepare"))
        self.assert_no_credentials(prepared)
        build = json.loads(record.read_text())
        self.assertEqual(build["env"], PUBLISHER)
        self.assertEqual(record.stat().st_mode & 0o777, 0o600)
        self.assertEqual(build["argv"], ["build", "--locked", "--bin", "syncjetty",
                                         "--target-dir", str(self.profile / "target" / hashlib.sha256(os.fsencode(REPO.resolve())).hexdigest()[:16]), "--message-format=json"])
        first = self.show()
        self.assertEqual(first["binary"], str(self.profile / "bin" / "syncjetty"))
        self.assertTrue(os.access(first["binary"], os.X_OK))
        self.assertEqual(first["gates"], {})
        self.assertEqual(first["processes"], {})
        self.assertIsNone(first["blocked"])
        self.assertEqual(first["kind"], "real-provider")
        self.success(self.cli("run", "gate", "browser-consent", "declined"))
        retained = self.show()
        self.assert_no_credentials(self.success(self.cli("prepare")))
        second = self.show()
        for key in ("id", "created", "keyring_application", "gates", "blocked"):
            self.assertEqual(second[key], retained[key])
        self.assertEqual(second["processes"], {})
        self.assertFalse(self.publisher.is_relative_to(self.run))

    def test_default_locations_follow_xdg_directories_without_creating_session(self):
        source = self.private_file(self.root / "default.env",
                                   f"SYNCJETTY_GOOGLE_CLIENT_ID='{CLIENT_ID}'\n"
                                   f"SYNCJETTY_GOOGLE_CLIENT_SECRET='{CLIENT_SECRET}'\n")
        result = self.success(self.command(DEV, "provision", "--from-env", source))
        self.assert_no_credentials(result)
        publisher = self.root / "default-config" / "syncjetty" / "publisher.json"
        self.assertEqual(json.loads(publisher.read_text()), PUBLISHER)
        self.assertEqual(publisher.stat().st_mode & 0o777, 0o600)
        self.assertFalse((self.root / "default-state" / "syncjetty-live" / "run").exists())

    def test_prepare_isolates_checkout_artifacts_and_records_provenance(self):
        self.success(self.provision())
        record = self.fake_cargo(checkout_artifacts=True)
        targets = []
        retained_id = None
        for index in range(2):
            checkout = self.root / f"checkout-{index}"
            scripts = checkout / "scripts"
            scripts.mkdir(parents=True)
            for source in (DEV, LIVE, REPO / "scripts" / "acceptance_step.py"):
                (scripts / source.name).write_bytes(source.read_bytes())
            artifact = ADAPTER + f"# checkout {index}\n"
            (checkout / "artifact").write_text(artifact)
            (checkout / ".gitignore").write_text("__pycache__/\n")
            def git(*args):
                return self.success(subprocess.run(
                    ["git", "-C", str(checkout), *args], env=self.env,
                    capture_output=True, text=True, timeout=5)).stdout.strip()
            git("init", "--quiet")
            git("add", ".")
            git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                "-c", "commit.gpgsign=false", "commit", "--quiet", "-m", "fixture")
            revision = git("rev-parse", "HEAD")
            if index:
                (checkout / "dirty-marker").write_text("untracked fixture\n")
            prepared = self.success(self.command(scripts / DEV.name, "--profile", self.profile,
                                                 "--publisher", self.publisher, "prepare"))
            self.assert_no_credentials(prepared)
            build = json.loads(record.read_text())
            targets.append(build["argv"][build["argv"].index("--target-dir") + 1])
            self.assertEqual(build["cwd"], str(checkout))
            session = self.show()
            self.assertEqual(Path(session["binary"]).read_text(), artifact)
            expected = {"checkout": str(checkout.resolve()), "revision": revision,
                        "dirty": bool(index), "sha256": hashlib.sha256(artifact.encode()).hexdigest()}
            self.assertEqual(session["provenance"], expected)
            published = self.profile / "bin" / "provenance.json"
            self.assertEqual(json.loads(published.read_text()), expected)
            self.assertEqual(published.stat().st_mode & 0o777, 0o600)
            for value in PUBLISHER.values():
                self.assertNotIn(value, published.read_text())
            if retained_id is not None:
                self.assertEqual(session["id"], retained_id)
            retained_id = session["id"]
        self.assertNotEqual(*targets)


    def test_prepare_refuses_running_session_without_replacing_binary_or_identity(self):
        self.success(self.provision())
        self.fake_cargo()
        self.success(self.cli("prepare"))
        self.addCleanup(lambda: self.cli("run", "stop", "--timeout", "1"))
        self.success(self.cli("run", "start", "--timeout", "1"))
        before = (self.run / "session.json").read_bytes()
        binary = self.profile / "bin" / "syncjetty"
        before_binary = binary.read_bytes()
        self.assertNotEqual(self.cli("prepare").returncode, 0)
        self.assertEqual((self.run / "session.json").read_bytes(), before)
        self.assertEqual(binary.read_bytes(), before_binary)

    def test_failed_build_does_not_initialize_or_replace_retained_session(self):
        self.success(self.provision())
        self.fake_cargo(fail=True)
        result = self.cli("prepare")
        self.assertNotEqual(result.returncode, 0)
        self.assert_no_credentials(result)
        self.assertFalse(self.run.exists())
        self.initialize()
        self.success(self.cli("adopt", "--session", self.source))
        before = (self.run / "session.json").read_bytes()
        result = self.cli("prepare")
        self.assertNotEqual(result.returncode, 0)
        self.assert_no_credentials(result)
        self.assertEqual((self.run / "session.json").read_bytes(), before)

    def test_adopt_moves_session_preserving_authorization_state_and_helper(self):
        self.initialize()
        for gate, decision in (("original-account", "approved"), ("browser-consent", "declined")):
            self.success(self.live(self.source, "gate", gate, decision))
        self.success(self.live(self.source, "capture", "--name", "before-move"))
        self.success(self.live(self.source, "record", "--name", "retained", "--kind", "real-provider",
                               "--outcome", "untested"))
        # An actual SQLite file represents retained settings, not a replacement fixture on adoption.
        database = self.source / "state" / "settings.sqlite"
        with sqlite3.connect(database) as connection:
            connection.execute("create table settings (name text primary key, value text)")
            connection.execute("insert into settings values ('account', 'fixture-account')")
        checkpoint = self.private_file(self.root / "checkpoint.json", "{}")
        rejected = self.live(self.source, "step", "--name", "permission-withheld",
                             "--checkpoint", checkpoint, "--", "/bin/true")
        self.assertNotEqual(rejected.returncode, 0)
        before = json.loads(self.success(self.live(self.source, "show")).stdout)
        evidence = {p.relative_to(self.source): p.read_bytes()
                    for p in (self.source / "evidence").rglob("*") if p.is_file()}
        database_bytes = database.read_bytes()
        self.success(self.cli("adopt", "--session", self.source))
        self.assertFalse(self.source.exists())
        after = self.show()
        for key in ("id", "created", "kind", "keyring_application", "secret_tool", "gates", "blocked"):
            self.assertEqual(after[key], before[key])
        self.assertEqual(after["root"], str(self.run))
        self.assertEqual(after["binary"], str(self.profile / "bin" / "syncjetty"))
        self.assertEqual((self.run / "state" / "settings.sqlite").read_bytes(), database_bytes)
        for relative, content in evidence.items():
            self.assertEqual((self.run / relative).read_bytes(), content)
        for event in before["events"]:
            self.assertIn(event, after["events"])
        helper = subprocess.run([str(self.run / "bin" / "secret-tool"), "store", "application",
                                 before["keyring_application"], "account", "fixture-account"],
                                input="credential-free-fixture-token", capture_output=True,
                                text=True, timeout=5, env=self.env)
        self.success(helper)
        self.assertNotIn("credential-free-fixture-token", helper.stdout + helper.stderr)
        self.assertEqual(json.loads(self.attributes.read_text()),
                         ["store", "application", before["keyring_application"], "account", "fixture-account"])
        self.assertEqual(self.show()["id"], before["id"])
        self.assertEqual(self.show()["gates"], before["gates"])

    def test_adopt_skips_stale_runtime_socket_and_can_retry_after_copy_failure(self):
        self.initialize()
        stale = self.source / "runtime" / "control.sock"
        with socket.socket(socket.AF_UNIX) as server:
            server.bind(str(stale))
        original = self.adapter.read_bytes()
        self.adapter.unlink()
        self.assertNotEqual(self.cli("adopt", "--session", self.source).returncode, 0)
        self.assertTrue(self.source.exists())
        self.assertFalse(self.run.exists())
        self.assertFalse((self.profile / "bin" / "syncjetty").exists())
        self.adapter.write_bytes(original)
        self.adapter.chmod(0o700)
        self.success(self.cli("adopt", "--session", self.source))
        self.assertFalse((self.run / "runtime" / "control.sock").exists())
        self.assertFalse(self.source.exists())

    def test_adopt_refuses_existing_destination_without_changing_either_session(self):
        self.initialize()
        self.success(self.cli("adopt", "--session", self.source))
        retained = (self.run / "session.json").read_bytes()
        self.initialize()
        source = (self.source / "session.json").read_bytes()
        self.assertNotEqual(self.cli("adopt", "--session", self.source).returncode, 0)
        self.assertEqual((self.source / "session.json").read_bytes(), source)
        self.assertEqual((self.run / "session.json").read_bytes(), retained)

    def test_adopt_refuses_controlled_adapter_and_active_real_session(self):
        self.initialize(kind="controlled-adapter")
        self.assertNotEqual(self.cli("adopt", "--session", self.source).returncode, 0)
        self.assertTrue(self.source.exists())
        self.assertFalse(self.run.exists())
        other = self.root / "active"
        self.success(self.live(other, "init", "--binary", self.adapter, "--kind", "real-provider"))
        self.addCleanup(lambda: self.live(other, "stop", "--timeout", "1"))
        self.success(self.live(other, "start", "--timeout", "1"))
        before = (other / "session.json").read_bytes()
        self.assertNotEqual(self.cli("adopt", "--session", other).returncode, 0)
        self.assertEqual((other / "session.json").read_bytes(), before)
        self.assertFalse(self.run.exists())

    def test_run_requires_retained_session_and_cannot_reinitialize_it(self):
        self.assertNotEqual(self.cli("run", "show").returncode, 0)
        self.assertFalse(self.run.exists())
        self.initialize()
        self.success(self.cli("adopt", "--session", self.source))
        before = self.show()
        result = self.cli("run", "init", "--binary", self.adapter, "--kind", "real-provider")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.show()["id"], before["id"])
        self.success(self.cli("run", "gate", "upload", "declined"))
        self.assertEqual(self.show()["gates"]["upload"], "declined")

    def test_prepare_retains_actual_wayland_socket_without_changing_desktop(self):
        self.success(self.provision())
        self.fake_cargo()
        desktop = self.root / "desktop-runtime"
        desktop.mkdir(mode=0o700)
        wayland = desktop / "wayland-fixture"
        with socket.socket(socket.AF_UNIX) as server:
            server.bind(str(wayland))
            env = self.env.copy()
            env.update(XDG_RUNTIME_DIR=str(desktop), WAYLAND_DISPLAY=wayland.name,
                       DISPLAY=":fixture", XAUTHORITY=str(self.root / "desktop-auth"))
            self.success(self.command(DEV, "--profile", self.profile, "--publisher", self.publisher,
                                      "prepare", env=env))
            forwarded = self.run / "runtime" / wayland.name
            self.assertTrue(forwarded.is_symlink())
            self.assertEqual(forwarded.resolve(), wayland)
            self.assertTrue(wayland.is_socket())
            self.assertEqual(sorted(p.name for p in desktop.iterdir()), [wayland.name])
            previous = forwarded
            desktop2 = self.root / "desktop-runtime2"
            desktop2.mkdir(mode=0o700)
            with socket.socket(socket.AF_UNIX) as other:
                other.bind(str(desktop2 / wayland.name))
                env["XDG_RUNTIME_DIR"] = str(desktop2)
                self.success(self.command(DEV, "--profile", self.profile, "--publisher", self.publisher,
                                          "prepare", env=env))
                self.assertEqual(previous.resolve(), desktop2 / wayland.name)


if __name__ == "__main__":
    unittest.main()
