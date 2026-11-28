#!/usr/bin/env python3
"""Create local upload material and verify explicitly captured public metadata.

No network calls, authorization, uploads, or remote deletion are performed.
"""
import argparse
import json
import os
from pathlib import Path
import sys


FOLDER_MIME = "application/vnd.google-apps.folder"
FILE_MIME = "text/plain"
COUNTS = {
    "files": 1003,
    "folders": 3,
    "entries": 1005,
    "direct_children": {".": 1002, "nested": 2, "nested/deeper": 1},
}


def expected_manifest():
    return {
        "version": 1,
        "root": "files",
        "counts": COUNTS,
        "listings": {
            ".": [
                {"name": f"file-{number:04d}.txt", "mime_type": FILE_MIME}
                for number in range(1, 1002)
            ] + [{"name": "nested", "mime_type": FOLDER_MIME}],
            "nested": [
                {"name": "nested.txt", "mime_type": FILE_MIME},
                {"name": "deeper", "mime_type": FOLDER_MIME},
            ],
            "nested/deeper": [{"name": "deep.txt", "mime_type": FILE_MIME}],
        },
    }


def create(directory):
    # Exclusive mkdir is also the safety gate: never adopt existing user material.
    directory.mkdir(mode=0o700)
    directory.chmod(0o700)
    manifest = expected_manifest()
    files = directory / "files"
    files.mkdir(mode=0o700)
    (files / "nested").mkdir(mode=0o700)
    (files / "nested/deeper").mkdir(mode=0o700)
    for relative, entries in manifest["listings"].items():
        for entry in entries:
            if entry["mime_type"] == FILE_MIME:
                path = files / relative / entry["name"]
                descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
                os.close(descriptor)
    with (directory / "manifest.json").open("x", encoding="utf-8") as output:
        json.dump(manifest, output, indent=2)
        output.write("\n")
    print("created files=1003 folders=3 entries=1005")


def require(condition):
    if not condition:
        raise ValueError("invalid fixture observation")


def object_pairs(pairs):
    result = {}
    for key, value in pairs:
        require(key not in result)
        result[key] = value
    return result


def read_json(path):
    with path.open(encoding="utf-8") as source:
        return json.load(source, object_pairs_hook=object_pairs)


def verify(directory, snapshot_path, account_id, folder_id):
    require(bool(account_id.strip()) and bool(folder_id.strip()))
    manifest = read_json(directory / "manifest.json")
    expected = expected_manifest()
    require(manifest == expected)
    snapshot = read_json(snapshot_path)
    require(isinstance(snapshot, dict))
    accounts = snapshot["accounts"]
    require(isinstance(accounts, list))
    selected = []
    for account in accounts:
        require(isinstance(account, dict))
        identity = account["identity"]
        require(isinstance(identity, dict))
        if identity["id"] == account_id:
            selected.append(account)
    require(len(selected) == 1)
    listings = selected[0]["listings"]
    require(isinstance(listings, list))
    by_folder = {}
    for listing in listings:
        require(isinstance(listing, dict))
        identifier = listing["folder_id"]
        require(isinstance(identifier, str) and bool(identifier.strip()))
        require(identifier not in by_folder)
        by_folder[identifier] = listing

    # IDs are learned solely from observed folder entries, never from the local
    # manifest. Reserve the remote root too: a child cannot be its own ancestor.
    seen_ids = {folder_id}
    folders = {".": folder_id}
    for relative, expected_entries in expected["listings"].items():
        require(relative in folders)
        parent_id = folders[relative]
        require(parent_id in by_folder)
        listing = by_folder[parent_id]
        require(listing["state"] == "Complete")
        require(listing["next_page"] is None)
        require(listing.get("incomplete", False) is False)
        require(listing.get("replay_pending", False) is False)
        entries = listing["entries"]
        require(isinstance(entries, list) and len(entries) == len(expected_entries))
        expected_names = {entry["name"]: entry["mime_type"] for entry in expected_entries}
        seen_names = set()
        for entry in entries:
            require(isinstance(entry, dict))
            name = entry["name"]
            identifier = entry["id"]
            require(isinstance(name, str) and name in expected_names)
            require(name not in seen_names)
            seen_names.add(name)
            require(isinstance(identifier, str) and bool(identifier.strip()))
            require(identifier not in seen_ids)
            seen_ids.add(identifier)
            require(entry["mime_type"] == expected_names[name])
            require(entry["parents"] == [parent_id])
            if entry["mime_type"] == FOLDER_MIME:
                child_path = name if relative == "." else relative + "/" + name
                folders[child_path] = identifier
        require(seen_names == set(expected_names))
    print("verified files=1003 folders=3 entries=1005")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    create_parser = commands.add_parser("create", help="exclusively create a private local fixture")
    create_parser.add_argument("--directory", type=Path, required=True)
    verify_parser = commands.add_parser("verify", help="verify captured public Snapshot metadata")
    verify_parser.add_argument("--directory", type=Path, required=True)
    verify_parser.add_argument("--snapshot", type=Path, required=True)
    verify_parser.add_argument("--account", required=True)
    verify_parser.add_argument("--folder", required=True)
    args = parser.parse_args()
    try:
        if args.command == "create":
            create(args.directory)
        else:
            verify(args.directory, args.snapshot, args.account, args.folder)
    except (OSError, ValueError, TypeError, KeyError):
        operation = "creation" if args.command == "create" else "verification"
        print(f"fixture: {operation} failed", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
