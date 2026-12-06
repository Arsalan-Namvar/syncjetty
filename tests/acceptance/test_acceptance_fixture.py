"""Credential-free fixture checks through the command-line/process boundary."""
import copy
import json
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import unittest


FIXTURE = Path(__file__).resolve().parents[2] / "scripts" / "acceptance_fixture.py"
FOLDER_MIME = "application/vnd.google-apps.folder"


class AcceptanceFixtureTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.directory = self.root / "fixture"
        self.snapshot_path = self.root / "snapshot.json"

    def cli(self, *args):
        return subprocess.run(
            [sys.executable, str(FIXTURE), *args],
            capture_output=True, text=True, check=False,
        )

    def create(self):
        result = self.cli("create", "--directory", str(self.directory))
        self.assertEqual(result.returncode, 0, result.stderr)
        return result

    def test_create_has_exact_empty_file_tree_and_private_local_manifest(self):
        result = self.create()
        files = self.directory / "files"
        direct = list(files.iterdir())
        self.assertEqual(len(direct), 1002)
        self.assertEqual(sum(path.is_file() for path in direct), 1001)
        self.assertEqual(
            {path.name for path in direct if path.is_file()},
            {f"file-{number:04d}.txt" for number in range(1, 1002)},
        )
        self.assertEqual({path.name for path in (files / "nested").iterdir()}, {"nested.txt", "deeper"})
        self.assertEqual({path.name for path in (files / "nested/deeper").iterdir()}, {"deep.txt"})
        self.assertEqual(len(list(files.rglob("*.txt"))), 1003)
        for path in files.rglob("*"):
            self.assertFalse(path.is_symlink())
            if path.is_file():
                self.assertTrue(stat.S_ISREG(path.stat().st_mode))
                self.assertEqual(path.read_bytes(), b"")
        self.assertEqual(stat.S_IMODE(self.directory.stat().st_mode), 0o700)
        manifest = json.loads((self.directory / "manifest.json").read_text())
        self.assertEqual(manifest["counts"], {
            "files": 1003, "folders": 3, "entries": 1005,
            "direct_children": {".": 1002, "nested": 2, "nested/deeper": 1},
        })
        self.assertEqual(set(manifest["listings"]), {".", "nested", "nested/deeper"})
        self.assertEqual(len(manifest["listings"]["."]), 1002)
        self.assertEqual(manifest["listings"]["nested/deeper"], [{"name": "deep.txt", "mime_type": "text/plain"}])
        for entries in manifest["listings"].values():
            for entry in entries:
                self.assertEqual(set(entry), {"name", "mime_type"})
        self.assertEqual(result.stdout, "created files=1003 folders=3 entries=1005\n")

    def test_create_refuses_existing_directory_without_changing_contents(self):
        self.directory.mkdir()
        sentinel = self.directory / "keep"
        sentinel.write_text("untouched")
        result = self.cli("create", "--directory", str(self.directory))
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(sentinel.read_text(), "untouched")
        self.assertEqual(list(self.directory.iterdir()), [sentinel])

    def test_create_refuses_symlink_directory(self):
        target = self.root / "target"
        target.mkdir()
        self.directory.symlink_to(target, target_is_directory=True)
        result = self.cli("create", "--directory", str(self.directory))
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(list(target.iterdir()), [])

    def observed_snapshot(self):
        def entry(identifier, name, parent, mime="text/plain"):
            return {
                "id": identifier, "name": name, "mime_type": mime,
                "parents": [parent], "modified_time": None, "size": "0",
            }

        def listing(folder, entries):
            return {
                "folder_id": folder, "entries": entries, "state": "Complete",
                "next_page": None, "last_success": 123,
                "incomplete": False, "change_cursor": None, "replay_pending": False,
            }

        return {
            "accounts": [{
                "identity": {"id": "account", "email": "private@example.invalid", "name": "Private", "root_id": "drive-root"},
                "mount_path": "/isolated/mount", "cache_bytes": 1024,
                "activated": True, "needs_reconnect": False,
                "listings": [
                    listing("fixture-root", [
                        entry(f"id-{number}", f"file-{number:04d}.txt", "fixture-root")
                        for number in range(1, 1002)
                    ] + [entry("nested-id", "nested", "fixture-root", FOLDER_MIME)]),
                    listing("nested-id", [
                        entry("nested-file-id", "nested.txt", "nested-id"),
                        entry("deeper-id", "deeper", "nested-id", FOLDER_MIME),
                    ]),
                    listing("deeper-id", [entry("deep-file-id", "deep.txt", "deeper-id")]),
                ],
            }],
            "authorizing": False, "notice": None,
            "notifications": {"status": "", "problems": []},
        }

    def verify(self, snapshot, account="account", folder="fixture-root"):
        self.snapshot_path.write_text(json.dumps(snapshot))
        return self.cli(
            "verify", "--directory", str(self.directory),
            "--snapshot", str(self.snapshot_path), "--account", account, "--folder", folder,
        )

    def assert_rejected(self, snapshot, **kwargs):
        result = self.verify(snapshot, **kwargs)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "")
        self.assertEqual(result.stderr, "fixture: verification failed\n")

    def test_verify_accepts_complete_exact_listings_in_any_order(self):
        self.create()
        snapshot = self.observed_snapshot()
        listings = snapshot["accounts"][0]["listings"]
        listings.reverse()
        for listing in listings:
            listing["entries"].reverse()
        result = self.verify(snapshot)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "verified files=1003 folders=3 entries=1005\n")
        self.assertEqual(result.stderr, "")

    def test_verify_requires_selected_account_and_root_folder(self):
        self.create()
        snapshot = self.observed_snapshot()
        self.assert_rejected(snapshot, account="other-account")
        self.assert_rejected(snapshot, folder="other-folder")
        snapshot["accounts"].append(copy.deepcopy(snapshot["accounts"][0]))
        self.assert_rejected(snapshot)

    def test_verify_rejects_missing_extra_and_duplicate_names(self):
        self.create()
        for mutation in ("missing", "extra", "duplicate"):
            with self.subTest(mutation=mutation):
                snapshot = self.observed_snapshot()
                entries = snapshot["accounts"][0]["listings"][0]["entries"]
                if mutation == "missing":
                    entries.pop(500)
                elif mutation == "extra":
                    extra = copy.deepcopy(entries[0])
                    extra.update(id="extra-id", name="unexpected.txt")
                    entries.append(extra)
                else:
                    entries[500]["name"] = entries[0]["name"]
                self.assert_rejected(snapshot)

    def test_verify_rejects_empty_duplicate_and_cross_listing_ids(self):
        self.create()
        for value in ("", " ", "id-1", "fixture-root", "nested-file-id", "deeper-id"):
            with self.subTest(identifier=value):
                snapshot = self.observed_snapshot()
                snapshot["accounts"][0]["listings"][0]["entries"][1]["id"] = value
                self.assert_rejected(snapshot)

    def test_verify_rejects_wrong_types_parents_and_nested_contents(self):
        self.create()
        cases = [
            (0, 1001, "mime_type", "text/plain"),
            (0, 0, "mime_type", FOLDER_MIME),
            (1, 0, "parents", ["fixture-root"]),
            (2, 0, "parents", []),
            (2, 0, "parents", ["deeper-id", "other-parent"]),
            (2, 0, "name", "wrong.txt"),
        ]
        for listing_index, entry_index, field, value in cases:
            with self.subTest(case=(listing_index, field, value)):
                snapshot = self.observed_snapshot()
                snapshot["accounts"][0]["listings"][listing_index]["entries"][entry_index][field] = value
                self.assert_rejected(snapshot)

    def test_verify_requires_complete_observation_regardless_of_page_length(self):
        self.create()
        for length in (0, 2, 999, 1002):
            for state in ("NotStarted", "Loading", "Partial", {"Failed": "private-provider-error"}):
                with self.subTest(length=length, state=state):
                    snapshot = self.observed_snapshot()
                    listing = snapshot["accounts"][0]["listings"][0]
                    listing["entries"] = listing["entries"][:length]
                    listing["state"] = state
                    self.assert_rejected(snapshot)

    def test_verify_rejects_unsettled_flags_in_every_listing(self):
        self.create()
        for listing_index in range(3):
            for field, value in (("next_page", "private-token"), ("incomplete", True), ("replay_pending", True), ("state", "Partial")):
                with self.subTest(listing=listing_index, field=field):
                    snapshot = self.observed_snapshot()
                    snapshot["accounts"][0]["listings"][listing_index][field] = value
                    self.assert_rejected(snapshot)

    def test_verify_rejects_complete_short_listing_without_assuming_page_size(self):
        self.create()
        for length in (0, 2, 999, 1000, 1001):
            with self.subTest(length=length):
                snapshot = self.observed_snapshot()
                listing = snapshot["accounts"][0]["listings"][0]
                listing["entries"] = listing["entries"][:length]
                self.assert_rejected(snapshot)

    def test_verify_rejects_missing_or_ambiguous_nested_listings(self):
        self.create()
        snapshot = self.observed_snapshot()
        snapshot["accounts"][0]["listings"].pop()
        self.assert_rejected(snapshot)
        snapshot = self.observed_snapshot()
        snapshot["accounts"][0]["listings"].append(copy.deepcopy(snapshot["accounts"][0]["listings"][1]))
        self.assert_rejected(snapshot)

    def test_verify_rejects_changed_manifest_and_malformed_snapshot_safely(self):
        self.create()
        manifest_path = self.directory / "manifest.json"
        manifest = json.loads(manifest_path.read_text())
        manifest["listings"]["."][0]["name"] = "private-provider-field"
        manifest_path.write_text(json.dumps(manifest))
        self.assert_rejected(self.observed_snapshot())
        self.snapshot_path.write_text("private-provider-error is not JSON")
        result = self.cli(
            "verify", "--directory", str(self.directory), "--snapshot", str(self.snapshot_path),
            "--account", "account", "--folder", "fixture-root",
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stderr, "fixture: verification failed\n")


if __name__ == "__main__":
    unittest.main()
