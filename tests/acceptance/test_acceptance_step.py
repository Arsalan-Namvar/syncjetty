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
    "notifications": {"status": "", "problems": []},
}
RUN_COMMAND = "Run: cargo test --locked --test acceptance_runner"
if not os.environ.get("SYNCJETTY_ACCEPTANCE_BINARY") or not os.environ.get("SYNCJETTY_ACCEPTANCE_SNAPSHOT"):
    raise RuntimeError(f"Acceptance tests require the Cargo wrapper. {RUN_COMMAND}")

# The Cargo wrapper constructs and serializes the real Rust Snapshot, not a second
# hand-maintained copy of its JSON schema.
STABLE_SNAPSHOT = json.loads(os.environ["SYNCJETTY_ACCEPTANCE_SNAPSHOT"])
AUTHORIZATION_SNAPSHOTS = json.loads(os.environ["SYNCJETTY_ACCEPTANCE_AUTHORIZATION_SNAPSHOTS"])
sys.path.insert(0, str(RUNNER.parent))
from acceptance_step import public_snapshot, stable_snapshot


class PublicSnapshotContractTests(unittest.TestCase):
    def test_rust_serialized_account_is_accepted_without_losing_fields(self):
        snapshot = public_snapshot(os.environ["SYNCJETTY_ACCEPTANCE_SNAPSHOT"])
        self.assertEqual(snapshot, STABLE_SNAPSHOT)
        account = snapshot["accounts"][0]
        self.assertEqual(account["mount_identity"], [42, 17])
        self.assertEqual(account["downloads"][0]["state"], {"Cached": {"bytes": 1}})
        self.assertEqual(account["downloads"][1]["state"], "Evicted")
        self.assertEqual(account["cache_usage"], {
            "evictable_bytes": 10, "protected_bytes": 20, "reclaimable_bytes": 5,
        })
        self.assertEqual(account["cache_access"], {"cached-content": 7})
        listing = account["listings"][0]
        self.assertEqual(listing["represented_collisions"], ["report.gdoc"])
        self.assertEqual(listing["change_cursor"], "cursor-1")
        entries = {entry["id"]: entry for entry in listing["entries"]}
        for identifier, kind in (("native-doc", "document"), ("native-sheet", "spreadsheet"),
                                 ("native-slides", "presentation")):
            self.assertEqual(entries[identifier]["mime_type"], f"application/vnd.google-apps.{kind}")
            self.assertIsNone(entries[identifier]["size"])
            self.assertIsNone(entries[identifier]["version"])
        self.assertEqual(entries["entry-b"]["modified_time"], "2026-11-30T10:00:00Z")
        self.assertEqual(entries["entry-b"]["access"], {
            "shared_with_me": True, "owners": ["owner@example.invalid"],
            "can_edit": False, "can_add_children": False,
        })
        failed, pending = account["uploads"]
        self.assertEqual(failed["state"], {"Failed": "Permission denied"})
        self.assertEqual(failed["attempt_generation"], 2)
        self.assertEqual(failed["committed_generation"], 1)
        self.assertTrue(failed["write_denied"])
        self.assertEqual(failed["baseline"], account["remote_files"][0])
        self.assertEqual(failed["baseline"]["revision"], "reviewed-etag")
        self.assertTrue(failed["baseline"]["can_edit"])
        self.assertFalse(failed["baseline"]["can_add_children"])
        self.assertEqual(pending["state"], "Pending")
        self.assertIsNone(pending["remote_id"])
        self.assertIsNone(pending["baseline"])
        self.assertIsNone(pending["attempt_generation"])
        self.assertFalse(pending["write_denied"])
        conflict = account["conflicts"][0]
        self.assertEqual(conflict["entry_id"], "entry-b")
        self.assertEqual(conflict["reason"], "Remote edit")
        self.assertEqual(conflict["review"]["local_generation"], 2)
        self.assertEqual(conflict["review"]["remote"], failed["baseline"])
        self.assertEqual(conflict["journal"]["choice"], "KeepBoth")
        self.assertIsNone(conflict["journal"]["copies"][0]["completed"])
        self.assertTrue(conflict["journal"]["copies"][0]["attempted"])
        change = account["namespace_changes"][0]
        self.assertEqual(change["entry_id"], "entry-b")
        self.assertEqual(change["baseline"], failed["baseline"])
        self.assertIsNone(change["desired"])
        self.assertEqual(change["error"], "Remote edit requires review")
        review = snapshot["disconnect_reviews"][0]
        self.assertEqual(review, {
            "identity": account["identity"], "mount_path": account["mount_path"],
            "mount": {"Failed": "Busy files retain the drive"},
            "pending_uploads": 2, "conflicts": 1, "namespace_changes": 1,
            "revision": "disconnect-revision", "removing": True,
            "export": {"destination": "/private/recovery", "manifest_digest": "manifest-digest"},
        })
        self.assertEqual(snapshot["disconnect_removals"][0], {
            "identity": account["identity"], "revision": review["revision"],
            "export": review["export"], "cache_files": ["pending-content"],
            "credentials_removed": False,
        })

    def test_rust_authorization_connect_reconnect_and_reservation_are_preserved(self):
        for name in ("connect", "reconnect", "connect-reservation", "reconnect-reservation"):
            with self.subTest(scenario=name):
                snapshot = AUTHORIZATION_SNAPSHOTS[name]
                self.assertEqual(public_snapshot(json.dumps(snapshot)), snapshot)
                field = "authorization_reservation" if name.endswith("reservation") else "authorization_operation"
                self.assertEqual(snapshot[field], {
                    "id": f"{name.split('-')[0]}-operation",
                    "reconnect": "account-1" if name.startswith("reconnect") else None,
                })

    def test_rust_successful_failed_and_cancelled_authorization_outcomes_are_preserved(self):
        snapshot = AUTHORIZATION_SNAPSHOTS["settled"]
        self.assertEqual(public_snapshot(json.dumps(snapshot)), snapshot)
        self.assertEqual(snapshot["authorization_outcomes"], [
            {"operation_id": "connect-success", "account_id": "account-1", "notice": None},
            {"operation_id": "reconnect-success", "account_id": "account-1", "notice": None},
            {"operation_id": "connect-failed", "account_id": None,
             "notice": "Authorization failed: consent denied"},
            {"operation_id": "reconnect-cancelled", "account_id": None,
             "notice": "Authorization cancelled"},
        ])

    def test_authorization_defaulted_notice_and_empty_optional_fields_are_accepted(self):
        snapshot = json.loads(json.dumps(AUTHORIZATION_SNAPSHOTS["settled"]))
        for outcome in snapshot["authorization_outcomes"]:
            del outcome["notice"]
        self.assertEqual(public_snapshot(json.dumps(snapshot)), snapshot)
        snapshot["authorization_outcomes"] = []
        snapshot["authorization_operation"] = None
        snapshot["authorization_reservation"] = None
        self.assertEqual(public_snapshot(json.dumps(snapshot)), snapshot)
        for field in ("authorization_outcomes", "authorization_operation", "authorization_reservation"):
            del snapshot[field]
        self.assertEqual(public_snapshot(json.dumps(snapshot)), snapshot)

    def test_malformed_unknown_and_secret_authorization_fields_are_rejected(self):
        cases = []
        for scenario, field in (("connect", "authorization_operation"),
                                ("reconnect-reservation", "authorization_reservation")):
            cases.extend((scenario, (field,), value) for value in (False, [], "operation"))
            for key, values in (("id", (None, False, 7)), ("reconnect", (False, 7, {})),
                                ("secret", ("not-public",)), ("unknown", ("not-public",))):
                cases.extend((scenario, (field, key), value) for value in values)
        cases.extend(("settled", ("authorization_outcomes",), value)
                     for value in (None, {}, "outcomes", [None]))
        for key, values in (("operation_id", (None, False, 7)), ("account_id", (False, 7, {})),
                            ("notice", (False, 7, {})), ("secret", ("not-public",)),
                            ("unknown", ("not-public",))):
            cases.extend(("settled", ("authorization_outcomes", 0, key), value) for value in values)
        for scenario, path, value in cases:
            with self.subTest(scenario=scenario, path=path, value=value):
                snapshot = json.loads(json.dumps(AUTHORIZATION_SNAPSHOTS[scenario]))
                target = snapshot
                for key in path[:-1]:
                    target = target[key]
                target[path[-1]] = value
                with self.assertRaises(ValueError):
                    public_snapshot(json.dumps(snapshot))
        for scenario, path in (("connect", ("authorization_operation", "id")),
                               ("connect", ("authorization_operation", "reconnect")),
                               ("reconnect-reservation", ("authorization_reservation", "id")),
                               ("reconnect-reservation", ("authorization_reservation", "reconnect")),
                               ("settled", ("authorization_outcomes", 0, "operation_id")),
                               ("settled", ("authorization_outcomes", 0, "account_id"))):
            with self.subTest(missing=path):
                snapshot = json.loads(json.dumps(AUTHORIZATION_SNAPSHOTS[scenario]))
                target = snapshot
                for key in path[:-1]:
                    target = target[key]
                del target[path[-1]]
                with self.assertRaises(ValueError):
                    public_snapshot(json.dumps(snapshot))

    def test_disconnect_without_export_and_defaulted_collections_is_accepted(self):
        snapshot = json.loads(json.dumps(STABLE_SNAPSHOT))
        snapshot["disconnect_reviews"][0]["export"] = None
        snapshot["disconnect_reviews"][0]["mount"] = "Unmounted"
        snapshot["disconnect_removals"][0]["export"] = None
        self.assertEqual(public_snapshot(json.dumps(snapshot)), snapshot)
        for field in ("disconnect_reviews", "disconnect_removals"):
            snapshot[field] = []
        self.assertEqual(public_snapshot(json.dumps(snapshot)), snapshot)
        for field in ("disconnect_reviews", "disconnect_removals"):
            del snapshot[field]
        self.assertEqual(public_snapshot(json.dumps(snapshot)), snapshot)

    def test_desktop_drive_errors_are_preserved_and_defaulted(self):
        snapshot = public_snapshot(os.environ["SYNCJETTY_ACCEPTANCE_SNAPSHOT"])
        self.assertEqual(snapshot["drive_presentation_error"], "Desktop device publication unavailable")
        self.assertEqual(snapshot["drive_unmount_errors"], {"account-1": "Busy files retain the drive"})
        snapshot["drive_presentation_error"] = None
        snapshot["drive_unmount_errors"] = {}
        self.assertEqual(public_snapshot(json.dumps(snapshot)), snapshot)
        for field in ("drive_presentation_error", "drive_unmount_errors"):
            del snapshot[field]
        self.assertEqual(public_snapshot(json.dumps(snapshot)), snapshot)
        for field, value in (("drive_presentation_error", False),
                             ("drive_unmount_errors", []),
                             ("drive_unmount_errors", {"account-1": None})):
            with self.subTest(field=field, value=value):
                malformed = dict(snapshot, **{field: value})
                with self.assertRaises(ValueError):
                    public_snapshot(json.dumps(malformed))

    def test_notification_contract_preserves_delivery_identity(self):
        snapshot = public_snapshot(os.environ["SYNCJETTY_ACCEPTANCE_SNAPSHOT"])
        self.assertEqual(snapshot["notifications"]["status"], "Desktop notifications available")
        delivered, pending = snapshot["notifications"]["problems"]
        self.assertEqual(delivered, {
            "key": '["account-1","upload","entry-b"]', "account_id": "account-1",
            "account_email": "test@example.invalid", "kind": "upload",
            "reason": "Local bytes are retained", "entry_id": "entry-b",
            "outcome": "Accepted", "native_id": 42, "server_owner": ":1.27",
        })
        for field in ("entry_id", "native_id", "server_owner"):
            self.assertIsNone(pending[field])
        for outcome in ("Pending", "Attempted", "Accepted", "Uncertain"):
            delivered["outcome"] = outcome
            self.assertEqual(public_snapshot(json.dumps(snapshot)), snapshot)
        for native_id in (0, 4294967295):
            delivered["native_id"] = native_id
            self.assertEqual(public_snapshot(json.dumps(snapshot)), snapshot)

    def test_invalid_notification_evidence_is_rejected(self):
        base = STABLE_SNAPSHOT["notifications"]
        mutations = [((), value) for value in (None, [], "status")]
        mutations += [(("status",), value) for value in (None, False, {})]
        mutations += [(("problems",), value) for value in (None, {}, [None], ["problem"])]
        mutations += [(("secret",), "not-public"), (("problems", 0, "secret"), "not-public")]
        for field in ("key", "account_id", "account_email", "kind", "reason"):
            mutations += [(("problems", 0, field), value) for value in (None, False, {})]
        for field in ("entry_id", "server_owner"):
            mutations += [(("problems", 0, field), value) for value in (False, 42, {})]
        mutations += [(("problems", 0, "outcome"), value)
                      for value in (None, False, {}, [], "Dismissed")]
        mutations += [(("problems", 0, "native_id"), value)
                      for value in (False, -1, 4294967296, 1.5, "42", {})]
        for path, value in mutations:
            with self.subTest(path=path, value=value):
                snapshot = json.loads(json.dumps(STABLE_SNAPSHOT))
                full_path = ("notifications", *path)
                target = snapshot
                for key in full_path[:-1]:
                    target = target[key]
                target[full_path[-1]] = value
                with self.assertRaises(ValueError):
                    public_snapshot(json.dumps(snapshot))
        paths = [("notifications",)]
        paths += [("notifications", key) for key in base]
        paths += [("notifications", "problems", 0, key) for key in base["problems"][0]]
        for path in paths:
            with self.subTest(missing=path):
                snapshot = json.loads(json.dumps(STABLE_SNAPSHOT))
                target = snapshot
                for key in path[:-1]:
                    target = target[key]
                del target[path[-1]]
                with self.assertRaises(ValueError):
                    public_snapshot(json.dumps(snapshot))

    def test_shortcut_evidence_is_preserved_and_stably_ordered(self):
        snapshot = json.loads(json.dumps(STABLE_SNAPSHOT))
        account = snapshot["accounts"][0]
        shortcut = account["listings"][0]["entries"][0]
        shortcut["shortcut"] = {
            "targetId": "target-b", "targetMimeType": "text/plain",
            "targetResourceKey": "resource-key",
        }
        target = json.loads(json.dumps(shortcut))
        target["id"] = "target-b"
        target["shortcut"] = None
        other = json.loads(json.dumps(target))
        other["id"] = "target-a"
        account["shortcut_targets"] = [target, other]
        account["shortcut_errors"] = {"broken-shortcut": "Target access denied"}
        account["pinned_shortcuts"] = ["shortcut-b", "shortcut-a"]
        self.assertEqual(public_snapshot(json.dumps(snapshot)), snapshot)
        expected = json.loads(json.dumps(snapshot))
        expected["accounts"][0]["shortcut_targets"].reverse()
        expected["accounts"][0]["pinned_shortcuts"].reverse()
        self.assertEqual(stable_snapshot(snapshot), stable_snapshot(expected))
        expected["accounts"][0]["listings"][0]["entries"][0]["shortcut"]["targetResourceKey"] = None
        self.assertEqual(public_snapshot(json.dumps(expected)), expected)
        self.assertNotEqual(stable_snapshot(snapshot), stable_snapshot(expected))

    def test_invalid_shortcut_evidence_is_rejected(self):
        details = {"targetId": "target", "targetMimeType": "text/plain", "targetResourceKey": None}
        for field, value in (
            ("shortcut_targets", {}),
            ("shortcut_targets", [{"secret": "not-public"}]),
            ("shortcut_errors", []),
            ("shortcut_errors", {"shortcut": None}),
            ("shortcut_errors", {"shortcut": {"secret": "not-public"}}),
            ("pinned_shortcuts", "shortcut"),
            ("pinned_shortcuts", [False]),
            ("pinned_shortcuts", [{"secret": "not-public"}]),
            ("shortcut", []),
            ("shortcut", {**details, "secret": "not-public"}),
            ("shortcut", {**details, "unknown": "not-public"}),
            ("shortcut", {**details, "targetId": None}),
            ("shortcut", {**details, "targetMimeType": False}),
            ("shortcut", {**details, "targetResourceKey": 42}),
            ("shortcut", {"targetId": "target", "targetMimeType": "text/plain"}),
        ):
            with self.subTest(field=field, value=value):
                snapshot = json.loads(json.dumps(STABLE_SNAPSHOT))
                account = snapshot["accounts"][0]
                if field == "shortcut":
                    target = json.loads(json.dumps(account["listings"][0]["entries"][0]))
                    target["shortcut"] = value
                    account["shortcut_targets"] = [target]
                else:
                    account[field] = value
                with self.assertRaises(ValueError):
                    public_snapshot(json.dumps(snapshot))

    def test_invalid_mutations_of_rust_snapshot_are_strictly_rejected(self):
        account = ("accounts", 0)
        listing = (*account, "listings", 0)
        upload = (*account, "uploads", 0)
        remote = (*account, "remote_files", 0)
        review = ("disconnect_reviews", 0)
        removal = ("disconnect_removals", 0)
        for path, value in (
            (("disconnect_reviews",), {}),
            (("disconnect_removals",), None),
            (review, {}),
            (removal, []),
            ((*review, "secret"), "not-public"),
            ((*review, "identity", "secret"), "not-public"),
            ((*review, "identity", "email"), False),
            ((*review, "mount_path"), None),
            ((*review, "mount"), "Unknown"),
            ((*review, "mount"), {"Failed": 1}),
            ((*review, "mount"), {"Failed": "busy", "secret": "not-public"}),
            ((*review, "pending_uploads"), True),
            ((*review, "conflicts"), -1),
            ((*review, "namespace_changes"), "1"),
            ((*review, "revision"), None),
            ((*review, "removing"), 1),
            ((*review, "export"), []),
            ((*review, "export", "destination"), False),
            ((*review, "export", "manifest_digest"), None),
            ((*review, "export", "secret"), "not-public"),
            ((*removal, "secret"), "not-public"),
            ((*removal, "identity", "id"), None),
            ((*removal, "revision"), 1),
            ((*removal, "export"), {"destination": "/private/recovery"}),
            ((*removal, "export", "manifest_digest"), {}),
            ((*removal, "export", "secret"), "not-public"),
            ((*removal, "cache_files"), "pending-content"),
            ((*removal, "cache_files"), [False]),
            ((*removal, "cache_files"), [{"secret": "not-public"}]),
            ((*removal, "credentials_removed"), "false"),
            (("secret",), "not-public"),
            ((*account, "secret"), "not-public"),
            ((*account, "cache_bytes"), True),
            ((*account, "cache_usage"), []),
            ((*account, "cache_usage"), {"evictable_bytes": 0}),
            ((*account, "cache_usage", "secret"), "not-public"),
            ((*account, "cache_usage", "evictable_bytes"), True),
            ((*account, "cache_usage", "protected_bytes"), -1),
            ((*account, "cache_usage", "reclaimable_bytes"), "5"),
            ((*account, "cache_access"), []),
            ((*account, "cache_access"), {"content": -1}),
            ((*account, "cache_access"), {"content": True}),
            ((*account, "cache_access"), {"content": {"secret": "not-public"}}),
            ((*account, "paused"), "true"),
            ((*account, "checking"), 1),
            ((*account, "last_successful_check"), -1),
            ((*account, "check_error"), False),
            ((*account, "mount_identity"), [42, -1]),
            ((*account, "downloads", 0, "state"), {"Cached": {"bytes": True}}),
            ((*account, "downloads", 0, "completed_entry", "secret"), "not-public"),
            ((*listing, "represented_collisions"), [{"secret": "not-public"}]),
            ((*listing, "verified_names"), {"entry-b": False}),
            ((*listing, "entries", 2, "mime_type"), 42),
            ((*listing, "entries", 2, "secret"), "not-public"),
            ((*listing, "entries", 2, "parents"), [False]),
            ((*listing, "entries", 0, "access", "owners"), [False]),
            ((*listing, "entries", 0, "access", "can_edit"), "true"),
            ((*listing, "entries", 0, "access", "secret"), "not-public"),
            ((*upload, "generation"), -1),
            ((*upload, "attempt_generation"), True),
            ((*upload, "committed_generation"), "1"),
            ((*upload, "write_denied"), 1),
            ((*upload, "state"), "Unrecognized"),
            ((*upload, "state"), {"Failed": 17}),
            ((*upload, "entry", "version"), 2),
            ((*upload, "baseline", "secret"), "not-public"),
            ((*upload, "baseline", "can_edit"), "true"),
            ((*remote, "entry", "size"), 1),
            ((*remote, "revision"), None),
            ((*account, "conflicts", 0, "reason"), None),
            ((*account, "conflicts", 0, "secret"), "not-public"),
            ((*account, "conflicts", 0, "review", "local_generation"), -1),
            ((*account, "conflicts", 0, "review", "secret"), "not-public"),
            ((*account, "conflicts", 0, "journal", "choice"), "Unrecognized"),
            ((*account, "conflicts", 0, "journal", "copies", 0, "attempted"), 1),
            ((*account, "namespace_changes", 0, "secret"), "not-public"),
            ((*account, "namespace_changes", 0, "attempted"), 1),
            ((*account, "namespace_changes", 0, "desired"), {"secret": "not-public"}),
            ((*account, "namespace_changes", 0, "observed", "revision"), None),
            ((*account, "namespace_changes", 0, "error"), False),
        ):
            with self.subTest(path=path):
                snapshot = json.loads(json.dumps(STABLE_SNAPSHOT))
                target = snapshot
                for key in path[:-1]:
                    target = target[key]
                target[path[-1]] = value
                with self.assertRaises(ValueError):
                    public_snapshot(json.dumps(snapshot))

    def test_required_rust_fields_cannot_disappear(self):
        for path in (("accounts", 0, "identity", "id"),
                     ("accounts", 0, "uploads", 0, "entry"),
                     ("accounts", 0, "uploads", 0, "baseline"),
                     ("accounts", 0, "conflicts", 0, "reason"),
                     ("accounts", 0, "remote_files", 0, "revision"),
                     ("disconnect_reviews", 0, "identity", "root_id"),
                     ("disconnect_reviews", 0, "pending_uploads"),
                     ("disconnect_reviews", 0, "export"),
                     ("disconnect_reviews", 0, "export", "manifest_digest"),
                     ("disconnect_removals", 0, "revision"),
                     ("disconnect_removals", 0, "export", "destination"),
                     ("disconnect_removals", 0, "cache_files"),
                     ("disconnect_removals", 0, "credentials_removed")):
            with self.subTest(path=path):
                snapshot = json.loads(json.dumps(STABLE_SNAPSHOT))
                target = snapshot
                for key in path[:-1]:
                    target = target[key]
                del target[path[-1]]
                with self.assertRaises(ValueError):
                    public_snapshot(json.dumps(snapshot))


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
            "import os, pathlib, sys, time\n"
            "root = pathlib.Path(os.environ['ACCEPTANCE_FIXTURE'])\n"
            "assert sys.argv[1:] == ['status']\n"
            "with (root / 'events').open('a') as output: output.write('capture\\n')\n"
            "time.sleep(float(os.environ.get('CAPTURE_DELAY', '0')))\n"
            "print((root / 'snapshot.json').read_text())\n"
            "if os.environ.get('FAIL_CAPTURE'):\n"
            "    print('original status failure', file=sys.stderr)\n"
            "    sys.exit(17)\n"
        )
        self.binary.chmod(0o700)

    def run_step(self, *, fail_capture=False, fail_action=False, runner_args=(),
                 capture_delay=0, action_script=None):
        action = action_script if action_script is not None else (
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
        env["CAPTURE_DELAY"] = str(capture_delay)
        if fail_capture:
            env["FAIL_CAPTURE"] = "1"
        return subprocess.run(
            [sys.executable, str(RUNNER), "--name", "pagination checkpoint",
             "--syncjetty", str(self.binary), "--checkpoint", str(self.checkpoint),
             *runner_args, "--", sys.executable, "-c", action, str(self.root)],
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

    def test_status_and_action_timeouts_stop_the_step(self):
        for stage in ("capture", "action"):
            with self.subTest(stage=stage):
                result = self.run_step(
                    runner_args=("--timeout", "0.1"),
                    capture_delay=1 if stage == "capture" else 0,
                    action_script="import time; time.sleep(1)",
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(f"{stage} failed", result.stderr)
                self.assertIn("timed out", result.stderr)
                self.assertFalse(self.action.exists())

    def test_timeout_requires_a_finite_positive_number(self):
        for timeout in ("0", "-1", "nan", "inf"):
            with self.subTest(timeout=timeout):
                result = self.run_step(runner_args=("--timeout", timeout))
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse(self.events.exists())

    def test_stable_checkpoint_still_retains_identity_settings_and_entries(self):
        for section, key, value in (
            ("identity", "email", "changed@example.invalid"),
            ("settings", "cache_bytes", 2048),
            ("entry", "name", "renamed"),
        ):
            with self.subTest(section=section):
                self.prepare_restart(STABLE_SNAPSHOT)
                changed = json.loads(json.dumps(STABLE_SNAPSHOT))
                account = changed["accounts"][0]
                target = (account["identity"] if section == "identity" else
                          account["listings"][0]["entries"][0] if section == "entry" else account)
                target[key] = value
                self.snapshot.write_text(json.dumps(changed))
                result = self.run_step(runner_args=("--stable",))
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse(self.action.exists())

    def test_stable_checkpoint_allows_notice_last_success_and_entry_order(self):
        self.prepare_restart(STABLE_SNAPSHOT)
        baseline = json.loads(json.dumps(STABLE_SNAPSHOT))
        self.checkpoint.write_text(json.dumps(baseline))
        changed = json.loads(json.dumps(baseline))
        changed["notice"] = "transient notice"
        changed["accounts"][0]["listings"][0]["last_success"] = 99
        changed["accounts"][0]["listings"][0]["entries"].reverse()
        changed["accounts"][0]["last_successful_check"] = 99
        self.snapshot.write_text(json.dumps(changed))
        result = self.run_step(runner_args=("--stable",))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.action.read_text(), "n")

    def test_failed_action_does_not_print_its_command_arguments(self):
        secret = "do-not-record-command-argument"
        result = self.run_step(action_script=f"# {secret}\nraise SystemExit(23)")
        self.assertEqual(result.returncode, 23)
        self.assertNotIn(secret, result.stdout + result.stderr)

    def prepare_restart(self, after):
        self.checkpoint.write_text(json.dumps(STABLE_SNAPSHOT))
        self.snapshot.write_text(json.dumps(STABLE_SNAPSHOT))
        (self.root / "after.json").write_text(json.dumps(after))
        return (
            "import pathlib, sys; root = pathlib.Path(sys.argv[1]); "
            "(root / 'snapshot.json').write_bytes((root / 'after.json').read_bytes())"
        )

    def test_restart_stable_comparison_ignores_only_transients_and_order(self):
        before = json.loads(json.dumps(STABLE_SNAPSHOT))
        second = json.loads(json.dumps(before["accounts"][0]))
        second["identity"]["id"] = "account-2"
        before["accounts"].append(second)
        before["accounts"][0]["listings"].append({
            **before["accounts"][0]["listings"][0], "folder_id": "nested",
        })
        after = json.loads(json.dumps(before))
        after["notice"] = "daemon restarted"
        after["accounts"].reverse()
        for account in after["accounts"]:
            account["listings"].reverse()
            for listing in account["listings"]:
                listing["last_success"] = 99
                listing["entries"].reverse()
        action = self.prepare_restart(after)
        self.snapshot.write_text(json.dumps(before))
        self.checkpoint.write_text(json.dumps(before))
        result = self.run_step(runner_args=("--stable", "--restart-check"),
                               action_script=action)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.events.read_text(), "capture\ncapture\n")

    def test_restart_stable_comparison_retains_durable_fields(self):
        for field, value in (
            ("next_page", "changed-page"), ("change_cursor", "changed-cursor"),
            ("incomplete", False), ("replay_pending", True), ("state", "Complete"),
        ):
            with self.subTest(field=field):
                after = json.loads(json.dumps(STABLE_SNAPSHOT))
                after["accounts"][0]["listings"][0][field] = value
                action = self.prepare_restart(after)
                result = self.run_step(runner_args=("--restart-check",),
                                       action_script=action)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("restart-assert failed", result.stderr)
                self.assertIn(field, result.stderr)

    def test_restart_retains_streamed_content_and_verified_namespace(self):
        for field, value in (
            ("downloads", []), ("mount_identity", [42, 18]),
        ):
            with self.subTest(field=field):
                after = json.loads(json.dumps(STABLE_SNAPSHOT))
                after["accounts"][0][field] = value
                result = self.run_step(runner_args=("--restart-check",), action_script=self.prepare_restart(after))
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("restart-assert failed", result.stderr)
                self.assertIn(field, result.stderr)

    def test_pending_mount_or_download_stops_checkpoint_action(self):
        for mount, downloads in (("Mounting", []), ("Mounted", [{"entry_id": "entry-a", "version": "2", "state": "Downloading"}])):
            with self.subTest(mount=mount):
                snapshot = json.loads(json.dumps(STABLE_SNAPSHOT))
                snapshot["accounts"][0].update(mount=mount, downloads=downloads)
                self.snapshot.write_text(json.dumps(snapshot))
                self.checkpoint.write_text(json.dumps(snapshot))
                result = self.run_step()
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("not settled", result.stderr)
                self.assertFalse(self.action.exists())

    def test_restart_does_not_bypass_explicit_checkpoint(self):
        action = self.prepare_restart(STABLE_SNAPSHOT)
        changed = json.loads(json.dumps(STABLE_SNAPSHOT))
        changed["accounts"][0]["identity"]["email"] = "different@example.invalid"
        self.checkpoint.write_text(json.dumps(changed))
        result = self.run_step(runner_args=("--restart-check",), action_script=action)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("pagination checkpoint: assert failed", result.stderr)
        self.assertEqual(self.events.read_text(), "capture\n")

    def evidence_contents(self, directory):
        return "\n".join(path.read_text() for path in directory.iterdir() if path.is_file())

    def test_restart_failure_preserves_adjacent_private_pre_and_post_evidence(self):
        after = json.loads(json.dumps(STABLE_SNAPSHOT))
        after["accounts"][0]["listings"][0]["change_cursor"] = "changed-cursor"
        action = self.prepare_restart(after)
        evidence = self.root / "evidence"
        result = self.run_step(
            runner_args=("--stable", "--restart-check", "--evidence-dir", str(evidence)),
            action_script=action,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(json.loads((evidence / "pre-status.json").read_text()), STABLE_SNAPSHOT)
        self.assertEqual(json.loads((evidence / "post-status.json").read_text()), after)
        self.assertEqual((evidence / "post-status.json").read_bytes(),
                         (self.root / "after.json").read_bytes() + b"\n")
        self.assertEqual(evidence.stat().st_mode & 0o777, 0o700)
        events = [json.loads(line) for line in (evidence / "events.jsonl").read_text().splitlines()]
        self.assertTrue(all(event["name"] == "pagination checkpoint" for event in events))
        self.assertTrue(all(event["timestamp"].endswith("+00:00") for event in events))
        self.assertTrue(any(event.get("event") == "comparison-failure" for event in events))
        self.assertTrue(any(event.get("event") == "action-exit" and event["returncode"] == 0
                            for event in events))
        for path in evidence.iterdir():
            self.assertEqual(path.stat().st_mode & 0o777, 0o600)
        before_retry = {path.name: path.read_bytes() for path in evidence.iterdir()}
        retried = self.run_step(runner_args=("--evidence-dir", str(evidence)), action_script=action)
        self.assertNotEqual(retried.returncode, 0)
        self.assertEqual({path.name: path.read_bytes() for path in evidence.iterdir()}, before_retry)

    def test_authorization_outcomes_survive_checkpoint_capture_and_restart_evidence(self):
        snapshot = AUTHORIZATION_SNAPSHOTS["settled"]
        action = self.prepare_restart(snapshot)
        self.snapshot.write_text(json.dumps(snapshot))
        self.checkpoint.write_text(json.dumps(snapshot))
        evidence = self.root / "authorization-evidence"
        result = self.run_step(
            runner_args=("--restart-check", "--evidence-dir", str(evidence)), action_script=action,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        for phase in ("pre", "post"):
            self.assertEqual(json.loads((evidence / f"{phase}-status.json").read_text()), snapshot)
        self.assertEqual(self.events.read_text(), "capture\ncapture\n")

    def test_restart_comparison_rejects_changed_authorization_outcome_identity_and_notice(self):
        before = AUTHORIZATION_SNAPSHOTS["settled"]
        for field, value in (("operation_id", "another-attempt"), ("account_id", "another-account"),
                             ("notice", "Authorization failed after restart")):
            with self.subTest(field=field):
                after = json.loads(json.dumps(before))
                after["authorization_outcomes"][0][field] = value
                action = self.prepare_restart(after)
                self.snapshot.write_text(json.dumps(before))
                self.checkpoint.write_text(json.dumps(before))
                evidence = self.root / f"changed-authorization-{field}"
                result = self.run_step(
                    runner_args=("--restart-check", "--evidence-dir", str(evidence)), action_script=action,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("restart-assert failed", result.stderr)
                self.assertEqual(json.loads((evidence / "post-status.json").read_text()), after)

    def test_authorizing_connect_and_reconnect_are_captured_but_never_settled(self):
        for name in ("connect", "reconnect"):
            with self.subTest(scenario=name):
                snapshot = AUTHORIZATION_SNAPSHOTS[name]
                self.snapshot.write_text(json.dumps(snapshot))
                self.checkpoint.write_text(json.dumps(snapshot))
                evidence = self.root / f"authorizing-{name}"
                result = self.run_step(runner_args=("--evidence-dir", str(evidence)))
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("assert failed", result.stderr)
                self.assertFalse(self.action.exists())
                self.assertEqual(json.loads((evidence / "pre-status.json").read_text()), snapshot)

    def test_secret_authorization_evidence_is_rejected_before_capture_or_action(self):
        for name, field in (("connect", "authorization_operation"),
                            ("reconnect-reservation", "authorization_reservation"),
                            ("settled", "authorization_outcomes")):
            with self.subTest(field=field):
                snapshot = json.loads(json.dumps(AUTHORIZATION_SNAPSHOTS[name]))
                target = snapshot[field][0] if field == "authorization_outcomes" else snapshot[field]
                target["secret"] = "must-not-be-recorded"
                self.snapshot.write_text(json.dumps(snapshot))
                self.checkpoint.write_text(json.dumps(AUTHORIZATION_SNAPSHOTS[name]))
                evidence = self.root / f"rejected-{field}"
                result = self.run_step(runner_args=("--evidence-dir", str(evidence)))
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse(self.action.exists())
                self.assertFalse((evidence / "pre-status.json").exists())
                self.assertNotIn("must-not-be-recorded", self.evidence_contents(evidence))

    def test_evidence_preserves_uploads_and_rejects_unknown_nested_fields(self):
        snapshot = json.loads(json.dumps(STABLE_SNAPSHOT))
        account = snapshot["accounts"][0]
        remote = account["remote_files"][0]
        self.checkpoint.write_text(json.dumps(snapshot))
        self.snapshot.write_text(json.dumps(snapshot))
        evidence = self.root / "upload-evidence"
        result = self.run_step(runner_args=("--evidence-dir", str(evidence)))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads((evidence / "pre-status.json").read_text()), snapshot)
        self.action.unlink()
        remote["secret"] = "must-not-be-recorded"
        self.snapshot.write_text(json.dumps(snapshot))
        rejected = self.root / "rejected-upload-evidence"
        result = self.run_step(runner_args=("--evidence-dir", str(rejected)))
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(self.action.exists())
        self.assertFalse((rejected / "pre-status.json").exists())
        self.assertNotIn("must-not-be-recorded", self.evidence_contents(rejected))

    def test_evidence_preserves_represented_collisions_and_rejects_invalid_names(self):
        snapshot = json.loads(json.dumps(STABLE_SNAPSHOT))
        listing = snapshot["accounts"][0]["listings"][0]
        listing["represented_collisions"] = ["report.gdoc"]
        self.checkpoint.write_text(json.dumps(snapshot))
        self.snapshot.write_text(json.dumps(snapshot))
        evidence = self.root / "collision-evidence"
        result = self.run_step(runner_args=("--evidence-dir", str(evidence)))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads((evidence / "pre-status.json").read_text()), snapshot)
        self.action.unlink()
        listing["represented_collisions"] = [{"secret": "must-not-be-recorded"}]
        self.snapshot.write_text(json.dumps(snapshot))
        rejected = self.root / "invalid-collision-evidence"
        result = self.run_step(runner_args=("--evidence-dir", str(rejected)))
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(self.action.exists())
        self.assertFalse((rejected / "pre-status.json").exists())
        self.assertNotIn("must-not-be-recorded", self.evidence_contents(rejected))

    def test_evidence_mode_excludes_action_arguments_and_output(self):
        secret = "do-not-record-action-secret"
        self.prepare_restart(STABLE_SNAPSHOT)
        evidence = self.root / "evidence"
        result = self.run_step(
            runner_args=("--evidence-dir", str(evidence)),
            action_script=f"import sys; print('{secret}'); print('{secret}', file=sys.stderr); sys.exit(23)",
        )
        self.assertEqual(result.returncode, 23)
        self.assertNotIn(secret, result.stdout + result.stderr + self.evidence_contents(evidence))
        self.assertEqual((evidence / "pre-status.json").read_text(), self.snapshot.read_text() + "\n")

    def test_evidence_mode_rejects_arbitrary_status_without_recording_it(self):
        for output in ("malformed-secret", '{"secret": "structured-secret"}'):
            with self.subTest(output=output):
                self.snapshot.write_text(output)
                evidence = self.root / f"evidence-{len(output)}"
                result = self.run_step(runner_args=("--evidence-dir", str(evidence)), fail_capture=True)
                self.assertNotEqual(result.returncode, 0)
                recorded = result.stdout + result.stderr + self.evidence_contents(evidence)
                self.assertNotIn(output, recorded)
                self.assertNotIn("original status failure", recorded)
                self.assertFalse((evidence / "pre-status.json").exists())
                self.assertFalse(self.action.exists())

    def test_evidence_mode_keeps_valid_status_even_when_capture_fails(self):
        self.prepare_restart(STABLE_SNAPSHOT)
        evidence = self.root / "evidence"
        result = self.run_step(runner_args=("--evidence-dir", str(evidence)), fail_capture=True)
        self.assertEqual(result.returncode, 17)
        self.assertEqual((evidence / "pre-status.json").read_text(), self.snapshot.read_text() + "\n")
        self.assertNotIn("original status failure", result.stdout + result.stderr)
        self.assertFalse(self.action.exists())

    def test_action_timeout_evidence_records_exit_without_command_or_output(self):
        self.prepare_restart(STABLE_SNAPSHOT)
        evidence = self.root / "evidence"
        secret = "do-not-record-timeout-command"
        result = self.run_step(
            runner_args=("--evidence-dir", str(evidence), "--timeout", "0.1"),
            action_script=f"import time; print('{secret}', flush=True); time.sleep(1)",
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("action failed: timed out", result.stderr)
        self.assertNotIn(secret, result.stdout + result.stderr + self.evidence_contents(evidence))
        events = [json.loads(line) for line in (evidence / "events.jsonl").read_text().splitlines()]
        self.assertTrue(any(event.get("event") == "action-exit" and event["timed_out"]
                            for event in events))

    def test_successful_but_malformed_status_is_not_written_as_evidence(self):
        self.snapshot.write_text("malformed-secret")
        evidence = self.root / "evidence"
        result = self.run_step(runner_args=("--evidence-dir", str(evidence)))
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("malformed-secret", result.stdout + result.stderr + self.evidence_contents(evidence))
        self.assertFalse((evidence / "pre-status.json").exists())
        self.assertFalse(self.action.exists())


class ActualTuiAcceptanceTests(unittest.TestCase):
    def test_failed_checkpoint_keeps_actual_tui_open_then_matching_checkpoint_quits(self):
        binary = os.environ.get("SYNCJETTY_ACCEPTANCE_BINARY")
        self.assertTrue(binary, RUN_COMMAND)
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            runtime = root / "runtime"
            runtime.mkdir(mode=0o700)
            env = dict(os.environ, XDG_RUNTIME_DIR=str(runtime), XDG_STATE_HOME=str(root / "state"))
            # This fixture exercises terminal IPC, not desktop integration. Its
            # private runtime has no session bus; do not attach a detached tray
            # to the user's desktop through an inherited bus address.
            env.pop("DBUS_SESSION_BUS_ADDRESS", None)
            env.pop("DBUS_STARTER_ADDRESS", None)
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
                    if status.returncode == 0 and public_snapshot(status.stdout)["notifications"]["status"]:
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
                checkpoint.write_text(json.dumps({"accounts": [], "authorizing": False, "notice": "unexpected notice", "notifications": {"status": "", "problems": []}}))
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
