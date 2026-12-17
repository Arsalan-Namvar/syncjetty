"""One explicit public-status capture, settled checkpoint assertion, then action."""
import argparse
from copy import deepcopy
from datetime import datetime, timezone
import difflib
import json
import math
import os
from pathlib import Path
import subprocess
import signal
import sys


def positive_timeout(value):
    timeout = float(value)
    if not math.isfinite(timeout) or timeout <= 0:
        raise argparse.ArgumentTypeError("timeout must be a finite positive number")
    return timeout


def stable_snapshot(snapshot):
    """Keep every durable field, sorting only collections with public stable IDs."""
    stable = deepcopy(snapshot)
    stable.pop("notice", None)
    for account in stable["accounts"]:
        account.pop("last_successful_check", None)
        if "shortcut_targets" in account:
            account["shortcut_targets"].sort(key=lambda target: target["id"])
        if "pinned_shortcuts" in account:
            account["pinned_shortcuts"].sort()
        if "pins" in account:
            account["pins"].sort(key=lambda pin: pin["entry_id"])
            for pin in account["pins"]:
                if pin.get("progress") is not None:
                    pin["progress"]["entries"].sort(key=lambda entry: entry["entry_id"])
                    pin["progress"]["exceptions"].sort(key=lambda entry: (entry["entry_id"], entry["reason"]))
        for listing in account["listings"]:
            if "duplicate_names" in listing:
                listing["duplicate_names"].sort()
            listing.pop("last_success", None)
            listing["entries"].sort(key=lambda entry: entry["id"])
        account["listings"].sort(key=lambda listing: listing["folder_id"])
    stable["accounts"].sort(key=lambda account: account["identity"]["id"])
    return stable


def assert_settled(snapshot):
    if any(account.get("checking", False) or account.get("mount") == "Mounting" or any(
        download["state"] == "Downloading" for download in account.get("downloads", [])
    ) for account in snapshot["accounts"]):
        raise AssertionError("snapshot is not settled (check/mount/download still loading)")
    if snapshot["authorizing"] or any(
        listing["state"] == "Loading"
        for account in snapshot["accounts"] for listing in account["listings"]
    ):
        raise AssertionError("snapshot is not settled (authorization/discovery still loading)")


def assert_snapshot(expected, snapshot, *, stable=False):
    assert_settled(snapshot)
    if stable:
        expected, snapshot = stable_snapshot(expected), stable_snapshot(snapshot)
    if snapshot != expected:
        difference = "".join(difflib.unified_diff(
            (json.dumps(expected, indent=2, sort_keys=True) + "\n").splitlines(keepends=True),
            (json.dumps(snapshot, indent=2, sort_keys=True) + "\n").splitlines(keepends=True),
            fromfile="expected checkpoint", tofile="captured status",
        ))
        raise AssertionError(f"checkpoint comparison failed:\n{difference}")


def public_snapshot(raw):
    """Reject arbitrary JSON before preserving raw public-status evidence."""
    snapshot = json.loads(raw)

    def fields(value, required, optional=()):
        if not isinstance(value, dict) or not set(required) <= value.keys() or set(value) - set(required) - set(optional):
            raise ValueError("invalid public status shape")

    def text(value, nullable=False):
        if not isinstance(value, str) and not (nullable and value is None):
            raise ValueError("invalid public status text")

    def boolean(value):
        if type(value) is not bool:
            raise ValueError("invalid public status flag")

    def sequence(value):
        if not isinstance(value, list):
            raise ValueError("invalid public status collection")
        return value

    def natural(value):
        if type(value) is not int or value < 0:
            raise ValueError("invalid public status byte count or identity")

    def variant_state(value, variants):
        if isinstance(value, dict):
            fields(value, ("Failed",))
            text(value["Failed"])
        elif value not in variants:
            raise ValueError("invalid public status state")

    def pin_state(state):
        if state == "Queued":
            return
        if not isinstance(state, dict) or len(state) != 1:
            raise ValueError("invalid public pin state")
        if "Error" in state:
            text(state["Error"])
        elif "Available" in state:
            fields(state["Available"], ("bytes",))
            natural(state["Available"]["bytes"])
        elif "Downloading" in state:
            fields(state["Downloading"], ("bytes", "total"))
            natural(state["Downloading"]["bytes"])
            natural(state["Downloading"]["total"])
        else:
            raise ValueError("invalid public pin state")

    def entry(value):
        fields(value, ("id", "name", "mime_type", "parents", "modified_time", "size"), ("version", "content_revision", "access", "shortcut"))
        for key in ("id", "name", "mime_type"):
            text(value[key])
        for parent in sequence(value["parents"]):
            text(parent)
        for key in ("modified_time", "size", "version", "content_revision"):
            text(value.get(key), nullable=True)
        access = value.get("access")
        if access is not None:
            fields(access, ("shared_with_me", "owners", "can_edit", "can_add_children"))
            for key in ("shared_with_me", "can_edit", "can_add_children"):
                boolean(access[key])
            for owner in sequence(access["owners"]):
                text(owner)
        shortcut = value.get("shortcut")
        if shortcut is not None:
            fields(shortcut, ("targetId", "targetMimeType", "targetResourceKey"))
            text(shortcut["targetId"])
            text(shortcut["targetMimeType"])
            text(shortcut["targetResourceKey"], nullable=True)

    def remote_file(value):
        fields(value, ("entry", "revision", "can_edit", "can_add_children"))
        entry(value["entry"])
        text(value["revision"])
        boolean(value["can_edit"])
        boolean(value["can_add_children"])

    def conflict_review(value):
        fields(value, ("local", "local_generation", "local_digest", "remote"))
        entry(value["local"])
        natural(value["local_generation"])
        text(value["local_digest"])
        remote_file(value["remote"])

    def conflict_journal(value):
        fields(value, ("choice", "original", "local_source", "copies", "drive_source", "drive_digest",
                       "drive_remote", "original_attempt", "original_result", "rename_from", "rename_result"))
        if value["choice"] not in ("KeepLocal", "KeepDrive", "KeepBoth"):
            raise ValueError("invalid public conflict choice")
        conflict_review(value["original"])
        text(value["local_source"])
        text(value["drive_source"], nullable=True)
        text(value["drive_digest"], nullable=True)
        for key in ("drive_remote", "original_attempt", "original_result", "rename_from", "rename_result"):
            if value[key] is not None:
                remote_file(value[key])
        for copy in sequence(value["copies"]):
            fields(copy, ("source", "digest", "remote", "entry", "attempted", "completed"))
            text(copy["source"])
            text(copy["digest"])
            remote_file(copy["remote"])
            entry(copy["entry"])
            boolean(copy["attempted"])
            if copy["completed"] is not None:
                remote_file(copy["completed"])

    fields(snapshot, ("accounts", "authorizing", "notice", "notifications"),
           ("disconnect_reviews", "disconnect_removals", "drive_presentation_error", "drive_unmount_errors",
            "authorization_operation", "authorization_reservation", "authorization_outcomes", "current_download_error"))
    for key in ("authorization_operation", "authorization_reservation"):
        operation = snapshot.get(key)
        if operation is not None:
            fields(operation, ("id", "reconnect"))
            text(operation["id"])
            text(operation["reconnect"], nullable=True)
    for outcome in sequence(snapshot.get("authorization_outcomes", [])):
        fields(outcome, ("operation_id", "account_id"), ("notice",))
        text(outcome["operation_id"])
        text(outcome["account_id"], nullable=True)
        text(outcome.get("notice"), nullable=True)
    download_error = snapshot.get("current_download_error")
    if download_error is not None:
        if len(sequence(download_error)) != 3:
            raise ValueError("invalid public download error identity")
        for value in download_error:
            text(value)
    text(snapshot.get("drive_presentation_error"), nullable=True)
    unmount_errors = snapshot.get("drive_unmount_errors", {})
    if not isinstance(unmount_errors, dict):
        raise ValueError("invalid public drive unmount errors")
    for account_id, error in unmount_errors.items():
        text(account_id)
        text(error)
    notifications = snapshot["notifications"]
    fields(notifications, ("status", "problems"))
    text(notifications["status"])
    for problem in sequence(notifications["problems"]):
        fields(problem, ("key", "account_id", "account_email", "kind", "reason", "entry_id",
                         "outcome", "native_id", "server_owner"))
        for key in ("key", "account_id", "account_email", "kind", "reason"):
            text(problem[key])
        text(problem["entry_id"], nullable=True)
        text(problem["server_owner"], nullable=True)
        if problem["outcome"] not in ("Pending", "Attempted", "Accepted", "Uncertain"):
            raise ValueError("invalid public notification outcome")
        if problem["native_id"] is not None:
            natural(problem["native_id"])
            if problem["native_id"] > 4294967295:
                raise ValueError("invalid public notification identity")
    def public_identity(value):
        fields(value, ("id", "email", "name", "root_id"))
        for item in value.values():
            text(item)

    def disconnect_export(value):
        if value is not None:
            fields(value, ("destination", "manifest_digest"))
            text(value["destination"])
            text(value["manifest_digest"])

    boolean(snapshot["authorizing"])
    text(snapshot["notice"], nullable=True)
    for review in sequence(snapshot.get("disconnect_reviews", [])):
        fields(review, ("identity", "mount_path", "mount", "pending_uploads", "conflicts",
                        "namespace_changes", "revision", "export", "removing"))
        public_identity(review["identity"])
        text(review["mount_path"])
        variant_state(review["mount"], ("Unmounted", "Mounting", "Mounted"))
        for key in ("pending_uploads", "conflicts", "namespace_changes"):
            natural(review[key])
        text(review["revision"])
        disconnect_export(review["export"])
        boolean(review["removing"])
    for removal in sequence(snapshot.get("disconnect_removals", [])):
        fields(removal, ("identity", "revision", "export", "cache_files", "credentials_removed"))
        public_identity(removal["identity"])
        text(removal["revision"])
        disconnect_export(removal["export"])
        for filename in sequence(removal["cache_files"]):
            text(filename)
        boolean(removal["credentials_removed"])
    for account in sequence(snapshot["accounts"]):
        fields(account, ("identity", "mount_path", "cache_bytes", "activated", "needs_reconnect", "listings"),
               ("work_offline", "paused", "checking", "last_successful_check", "check_error", "mount", "mount_identity", "downloads", "uploads", "conflicts", "remote_files", "discovery_holds", "pending_deletions", "cached_entries", "namespace_changes", "shortcut_targets", "shortcut_errors", "pinned_shortcuts", "pins", "cache_usage", "cache_access", "credential_health"))
        public_identity(account["identity"])
        text(account["mount_path"])
        if type(account["cache_bytes"]) is not int or account["cache_bytes"] < 0:
            raise ValueError("invalid public status cache budget")
        if "cache_usage" in account:
            usage = account["cache_usage"]
            fields(usage, ("evictable_bytes", "protected_bytes", "reclaimable_bytes"))
            for value in usage.values():
                natural(value)
        access = account.get("cache_access", {})
        if not isinstance(access, dict):
            raise ValueError("invalid public cache access")
        for filename, recency in access.items():
            text(filename)
            natural(recency)
        boolean(account["activated"])
        boolean(account["needs_reconnect"])
        if account.get("credential_health", "unknown") not in (
            "unknown", "available", "locked", "unavailable", "missing", "cancelled", "other"
        ):
            raise ValueError("invalid public credential health")
        boolean(account.get("work_offline", False))
        boolean(account.get("paused", False))
        boolean(account.get("checking", False))
        text(account.get("check_error"), nullable=True)
        if account.get("last_successful_check") is not None:
            natural(account["last_successful_check"])
        scopes = account.get("change_scopes", {})
        if not isinstance(scopes, dict):
            raise ValueError("invalid change scopes")
        for folder, scope in scopes.items():
            text(folder)
            text(scope)
        for target in sequence(account.get("shortcut_targets", [])):
            entry(target)
        for identifier in sequence(account.get("pinned_shortcuts", [])):
            text(identifier)
        for pin in sequence(account.get("pins", [])):
            fields(pin, ("entry_id", "state"), ("progress",))
            text(pin["entry_id"])
            pin_state(pin["state"])
            progress = pin.get("progress")
            if progress is not None:
                fields(progress, ("entries", "exceptions", "discovery_complete"))
                boolean(progress["discovery_complete"])
                for leaf in sequence(progress["entries"]):
                    fields(leaf, ("entry_id", "state"))
                    text(leaf["entry_id"])
                    pin_state(leaf["state"])
                for exception in sequence(progress["exceptions"]):
                    fields(exception, ("entry_id", "reason"))
                    text(exception["entry_id"])
                    text(exception["reason"])
        shortcut_errors = account.get("shortcut_errors", {})
        if not isinstance(shortcut_errors, dict):
            raise ValueError("invalid shortcut errors")
        for identifier, reason in shortcut_errors.items():
            text(identifier)
            text(reason)
        holds = account.get("discovery_holds", {})
        if not isinstance(holds, dict):
            raise ValueError("invalid discovery holds")
        for identity, reason in holds.items():
            text(identity)
            text(reason)
        for deleted in sequence(account.get("pending_deletions", [])):
            entry(deleted)
        for cached in sequence(account.get("cached_entries", [])):
            entry(cached)
        if "mount" in account:
            variant_state(account["mount"], ("Unmounted", "Mounting", "Mounted"))
        if account.get("mount_identity") is not None:
            identity = sequence(account["mount_identity"])
            if len(identity) != 2:
                raise ValueError("invalid public status mount identity")
            for value in identity:
                natural(value)
        for download in sequence(account.get("downloads", [])):
            fields(download, ("entry_id", "version", "state"), ("completed_entry",))
            text(download["entry_id"])
            text(download["version"], nullable=True)
            if download.get("completed_entry") is not None:
                entry(download["completed_entry"])
            content = download["state"]
            if isinstance(content, dict) and "Cached" in content:
                fields(content, ("Cached",))
                fields(content["Cached"], ("bytes",))
                natural(content["Cached"]["bytes"])
            else:
                variant_state(content, ("Downloading", "Evicted"))
        for remote in sequence(account.get("remote_files", [])):
            remote_file(remote)
        for conflict in sequence(account.get("conflicts", [])):
            fields(conflict, ("entry_id", "reason"), ("review", "journal"))
            text(conflict["entry_id"])
            text(conflict["reason"])
            if conflict.get("review") is not None:
                conflict_review(conflict["review"])
            if conflict.get("journal") is not None:
                conflict_journal(conflict["journal"])
        for change in sequence(account.get("namespace_changes", [])):
            fields(change, ("entry_id", "original", "baseline", "desired", "error", "attempted"), ("observed",))
            text(change["entry_id"])
            entry(change["original"])
            if change["baseline"] is not None:
                remote_file(change["baseline"])
            if change["desired"] is not None:
                entry(change["desired"])
            text(change["error"], nullable=True)
            boolean(change["attempted"])
            if change.get("observed") is not None:
                remote_file(change["observed"])
        for upload in sequence(account.get("uploads", [])):
            fields(upload, ("entry_id", "remote_id", "parent_id", "generation", "state", "baseline",
                            "entry", "committed_generation"), ("attempt_generation", "write_denied"))
            for key in ("entry_id", "parent_id"):
                text(upload[key])
            text(upload["remote_id"], nullable=True)
            for key in ("generation", "committed_generation"):
                natural(upload[key])
            if upload.get("attempt_generation") is not None:
                natural(upload["attempt_generation"])
            if "write_denied" in upload:
                boolean(upload["write_denied"])
            variant_state(upload["state"], ("Pending", "Uploading", "Uploaded"))
            entry(upload["entry"])
            if upload["baseline"] is not None:
                remote_file(upload["baseline"])
        for listing in sequence(account["listings"]):
            fields(listing, ("folder_id", "entries", "state", "next_page", "last_success"),
                   ("change_cursor", "retry_cursor", "incomplete", "replay_pending", "namespace_verified", "duplicate_names", "verified_names", "represented_collisions"))
            text(listing["folder_id"])
            text(listing["next_page"], nullable=True)
            text(listing.get("change_cursor"), nullable=True)
            text(listing.get("retry_cursor"), nullable=True)
            for key in ("incomplete", "replay_pending", "namespace_verified"):
                if key in listing:
                    boolean(listing[key])
            for key in ("duplicate_names", "represented_collisions"):
                for name in sequence(listing.get(key, [])):
                    text(name)
            verified = listing.get("verified_names", {})
            if not isinstance(verified, dict):
                raise ValueError("invalid public status verified names")
            for identifier, name in verified.items():
                text(identifier)
                text(name)
            if listing["last_success"] is not None and (
                type(listing["last_success"]) is not int or listing["last_success"] < 0
            ):
                raise ValueError("invalid public status timestamp")
            state = listing["state"]
            if isinstance(state, dict):
                fields(state, ("Failed",))
                text(state["Failed"])
            elif state not in ("NotStarted", "Loading", "Partial", "Complete"):
                raise ValueError("invalid public status discovery state")
            for item in sequence(listing["entries"]):
                entry(item)
    return snapshot


class Evidence:
    """An exclusive private stage directory; captures are never overwritten."""

    def __init__(self, path, name):
        path.mkdir(mode=0o700)
        path.chmod(0o700)
        self.path, self.name = path, name
        self.write("events.jsonl", b"")

    def write(self, filename, raw):
        fd = os.open(self.path / filename, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, "wb") as output:
            os.fchmod(output.fileno(), 0o600)
            output.write(raw)

    def event(self, stage, event, **metadata):
        record = {"timestamp": datetime.now(timezone.utc).isoformat(),
                  "name": self.name, "stage": stage, "event": event, **metadata}
        with (self.path / "events.jsonl").open("a") as output:
            output.write(json.dumps(record, sort_keys=True) + "\n")


def run_action(action, timeout, evidence):
    # A shell action may spawn children: a timed-out stage must not keep acting.
    process = subprocess.Popen(action, start_new_session=True,
                               stdout=subprocess.DEVNULL if evidence else None,
                               stderr=subprocess.DEVNULL if evidence else None)
    try:
        code = process.wait(timeout=timeout)
    except BaseException:
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        process.wait()
        raise
    if code:
        raise subprocess.CalledProcessError(code, "action")


def main(argv=None, action_callback=None):
    """Run one gate; trusted callback(timeout_seconds) owns its deadline and terminal."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--name", required=True, help="Meaningful acceptance stage name")
    parser.add_argument("--syncjetty", default="syncjetty", help="Existing syncjetty binary")
    parser.add_argument("--checkpoint", required=True, type=Path, help="Reviewed expected status JSON")
    parser.add_argument("--timeout", type=positive_timeout, default=15.0,
                        help="Maximum seconds for each status capture and action (default: 15)")
    parser.add_argument("--stable", action="store_true",
                        help="Ignore notice/listing last_success and compare collections by stable ID")
    parser.add_argument("--restart-check", action="store_true",
                        help="Compare immediate post-action status with pre-action durable state")
    parser.add_argument("--evidence-dir", type=Path,
                        help="Create a new private stage evidence directory (must not already exist)")
    parser.add_argument("action", nargs=argparse.REMAINDER, help="After --: explicit next TUI/control command")
    args = parser.parse_args(argv)
    action = args.action[1:] if args.action[:1] == ["--"] else args.action
    if not action and action_callback is None:
        parser.error("an explicit next action command is required after --")

    evidence = None
    stage = "evidence" if args.evidence_dir else "capture"

    def announce(value):
        nonlocal stage
        stage = value
        print(f"{args.name}: {stage}", file=sys.stderr, flush=True)
        if evidence:
            evidence.event(stage, "start")

    def capture(filename):
        if not evidence:
            captured = subprocess.run(
                [args.syncjetty, "status"], stdout=subprocess.PIPE, text=True,
                check=True, timeout=args.timeout,
            )
            return captured.stdout
        try:
            captured = subprocess.run(
                [args.syncjetty, "status"], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                check=False, timeout=args.timeout,
            )
        except subprocess.TimeoutExpired as error:
            evidence.event(stage, "capture-exit", returncode=None, timed_out=True)
            if error.stdout:
                try:
                    public_snapshot(error.stdout)
                except (ValueError, TypeError, KeyError):
                    evidence.event(stage, "parse-error")
                else:
                    evidence.write(filename, error.stdout)
            raise
        evidence.event(stage, "capture-exit", returncode=captured.returncode)
        try:
            snapshot = public_snapshot(captured.stdout)
        except (ValueError, TypeError, KeyError):
            evidence.event(stage, "parse-error")
            if captured.returncode:
                raise subprocess.CalledProcessError(captured.returncode, "status") from None
            raise ValueError("invalid public status") from None
        evidence.write(filename, captured.stdout)
        if captured.returncode:
            raise subprocess.CalledProcessError(captured.returncode, "status")
        return snapshot

    try:
        if args.evidence_dir:
            evidence = Evidence(args.evidence_dir, args.name)
        announce("capture")
        snapshot = capture("pre-status.json")
        announce("assert")
        if not evidence:
            snapshot = json.loads(snapshot)
        expected = (public_snapshot(args.checkpoint.read_bytes()) if evidence
                    else json.loads(args.checkpoint.read_text()))
        assert_snapshot(expected, snapshot, stable=args.stable)
        announce("action")
        if action_callback is not None:
            action_callback(args.timeout)
        else:
            run_action(action, args.timeout, evidence)
        if evidence:
            evidence.event(stage, "action-exit", returncode=0)
        if args.restart_check:
            announce("restart-capture")
            after = capture("post-status.json")
            announce("restart-assert")
            assert_snapshot(snapshot, json.loads(after) if not evidence else after, stable=True)
        if evidence:
            evidence.event(stage, "complete")
    except (subprocess.CalledProcessError, subprocess.TimeoutExpired, AssertionError,
            OSError, ValueError, KeyError, TypeError, RuntimeError) as error:
        code = 1
        if isinstance(error, subprocess.CalledProcessError):
            code = error.returncode if error.returncode > 0 else 128 - error.returncode
            message = f"subprocess exited {error.returncode}"
            if not args.evidence_dir and error.stdout:
                print(error.stdout, end="", flush=True)
        elif isinstance(error, (subprocess.TimeoutExpired, TimeoutError)):
            message = f"timed out after {args.timeout:g} seconds"
        else:
            message = type(error).__name__ if args.evidence_dir else str(error)
        if evidence:
            event = "comparison-failure" if isinstance(error, AssertionError) else "failure"
            if isinstance(error, AssertionError) and stage in ("assert", "restart-assert"):
                evidence.write("comparison-failure.txt", str(error).encode("utf-8"))
            evidence.event(stage, event, error_type=type(error).__name__, returncode=code)
            if stage == "action":
                evidence.event(stage, "action-exit", returncode=code,
                               timed_out=isinstance(error, (subprocess.TimeoutExpired, TimeoutError)))
        print(f"{args.name}: {stage} failed: {message}", file=sys.stderr, flush=True)
        return code
    return 0


if __name__ == "__main__":
    sys.exit(main())
