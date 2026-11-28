"""One explicit public-status capture, settled checkpoint assertion, then action."""
import argparse
import difflib
import json
from pathlib import Path
import subprocess
import sys


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--name", required=True, help="Meaningful acceptance stage name")
    parser.add_argument("--syncjetty", default="syncjetty", help="Existing syncjetty binary")
    parser.add_argument("--checkpoint", required=True, type=Path, help="Reviewed expected status JSON")
    parser.add_argument("action", nargs=argparse.REMAINDER, help="After --: explicit next TUI/control command")
    args = parser.parse_args()
    action = args.action[1:] if args.action[:1] == ["--"] else args.action
    if not action:
        parser.error("an explicit next action command is required after --")

    stage = "capture"
    try:
        print(f"{args.name}: {stage}", file=sys.stderr, flush=True)
        captured = subprocess.run(
            [args.syncjetty, "status"], stdout=subprocess.PIPE, text=True, check=True,
        )

        stage = "assert"
        print(f"{args.name}: {stage}", file=sys.stderr, flush=True)
        snapshot = json.loads(captured.stdout)
        expected = json.loads(args.checkpoint.read_text())
        if snapshot["authorizing"] or any(
            listing["state"] == "Loading"
            for account in snapshot["accounts"] for listing in account["listings"]
        ):
            raise AssertionError("snapshot is not settled (authorization/discovery still loading)")
        if snapshot != expected:
            difference = "".join(difflib.unified_diff(
                (json.dumps(expected, indent=2, sort_keys=True) + "\n").splitlines(keepends=True),
                (json.dumps(snapshot, indent=2, sort_keys=True) + "\n").splitlines(keepends=True),
                fromfile="expected checkpoint", tofile="captured status",
            ))
            raise AssertionError(f"checkpoint comparison failed:\n{difference}")

        stage = "action"
        print(f"{args.name}: {stage}", file=sys.stderr, flush=True)
        subprocess.run(action, check=True)
    except subprocess.CalledProcessError as error:
        # stderr is inherited. Preserve captured status stdout too, even on failure.
        if error.stdout:
            print(error.stdout, end="", flush=True)
        print(f"{args.name}: {stage} failed: {error}", file=sys.stderr, flush=True)
        return error.returncode if error.returncode > 0 else 128 - error.returncode
    except (AssertionError, OSError, ValueError, KeyError, TypeError) as error:
        print(f"{args.name}: {stage} failed: {error}", file=sys.stderr, flush=True)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
