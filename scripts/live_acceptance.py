"""Opt-in acceptance bookkeeping; never grants consent or mutates Drive."""
import argparse
from datetime import datetime, timezone
import fcntl
import hashlib
import json
import math
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import time
import termios
import uuid

import acceptance_step

KINDS = ("controlled-adapter", "real-provider", "user-reported", "harness-anomaly")
GATES = ("original-account", "second-account", "browser-consent", "upload", "revocation", "cleanup")
HERE = Path(__file__).resolve()


class StatusCaptureError(ValueError):
    """Safe failure category, never subprocess output."""


class StartupFailure(TimeoutError):
    def __init__(self, category, directory):
        self.category = category
        self.directory = directory
        super().__init__(category)


def diagnostic_stream():
    # Redact arbitrary daemon text entirely, including partial/oversized lines.
    # Only fixed categories are retained; provider bodies and tokens never are.
    categories = (
        (b"xdg_runtime_dir", "runtime directory unavailable"),
        (b"already owns", "daemon lock already owned"),
        (b"permission denied", "permission denied"),
        (b"address already in use", "control socket already in use"),
        (b"database is locked", "state database locked"),
    )
    written = 0
    while chunk := sys.stdin.buffer.read1(4096):
        lowered = chunk.lower()
        labels = [label for marker, label in categories if marker in lowered]
        message = ("; ".join(labels) if labels else "[redacted daemon output]") + "\n"
        if written + len(message) <= 65536:
            sys.stdout.write(message)
            sys.stdout.flush()
            written += len(message)


def now():
    return datetime.now(timezone.utc).isoformat()


def save(path, value):
    temporary = path.with_suffix(".tmp")
    with temporary.open("w") as stream:
        json.dump(value, stream, indent=2)
        stream.write("\n")
    temporary.replace(path)


def private(path):
    info = path.lstat()
    if path.is_symlink() or not path.is_dir() or info.st_uid != os.getuid() or info.st_mode & 0o077:
        raise ValueError("session directories must be private, owned, real directories")


def label(value):
    if not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,79}", value):
        raise argparse.ArgumentTypeError("use a short non-secret stage label (letters, digits, ._-)")
    return value


def seconds(value):
    number = float(value)
    if not math.isfinite(number) or number <= 0 or number > 3600:
        raise argparse.ArgumentTypeError("timeout must be finite, > 0 and <= 3600 seconds")
    return number


def identity(pid):
    try:
        text = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
        return None if text[0] == "Z" else text[19]
    except (OSError, IndexError):
        return None


class Session:
    def __init__(self, root):
        self.root = root
        private(root)
        for directory in ("runtime", "state", "evidence", "bin"):
            private(root / directory)
        self.path = root / "session.json"
        if self.path.is_symlink():
            raise ValueError("invalid session metadata")
        self.data = json.loads(self.path.read_text())
        if self.data["root"] != str(root):
            raise ValueError("session moved: retain the original path for socket/process isolation")

    def save(self):
        save(self.path, self.data)

    def event(self, action, **fields):
        self.data["events"].append({"at": now(), "action": action, **fields})
        self.save()

    def env(self):
        result = os.environ.copy()
        result.update(XDG_RUNTIME_DIR=str(self.root / "runtime"),
                      XDG_STATE_HOME=str(self.root / "state"),
                      SYNCJETTY_ACCEPTANCE_SESSION=self.data["id"],
                      PATH=str(self.root / "bin") + os.pathsep + result.get("PATH", ""))
        return result

    def verify_binary(self):
        provenance = self.data.get("provenance")
        if provenance:
            with open(self.data["binary"], "rb") as executable:
                digest = hashlib.file_digest(executable, "sha256").hexdigest()
            if digest != provenance["sha256"]:
                raise ValueError("prepared binary changed; run prepare before acceptance")

    def record_provenance(self, directory):
        if self.data.get("provenance"):
            save(directory / "provenance.json", self.data["provenance"])

    def evidence(self, name):
        path = self.root / "evidence" / f"{time.time_ns()}-{name}"
        return path

    def require(self, gates):
        for gate in gates:
            if self.data["gates"].get(gate) != "approved":
                raise ValueError("required human permission gate is not approved")

    def owned(self, role):
        handle = self.data["processes"].get(role)
        if not handle or identity(handle["pid"]) != handle["start"]:
            return None
        environment = Path(f"/proc/{handle['pid']}/environ").read_bytes().split(b"\0")
        if f"SYNCJETTY_ACCEPTANCE_SESSION={self.data['id']}".encode() not in environment:
            raise ValueError("process ownership could not be established; refusing to signal")
        return handle

    def stop(self, role, deadline):
        handle = self.owned(role)
        if handle:
            # pidfd prevents a reused PID from being signalled between check and kill.
            fd = os.pidfd_open(handle["pid"])
            try:
                if identity(handle["pid"]) != handle["start"]:
                    raise ValueError("process changed while stopping")
                signal.pidfd_send_signal(fd, signal.SIGTERM)
                while identity(handle["pid"]) == handle["start"]:
                    if time.monotonic() >= deadline:
                        raise TimeoutError("owned process did not stop before deadline")
                    time.sleep(min(0.02, max(0, deadline - time.monotonic())))
            finally:
                os.close(fd)
        self.data["processes"].pop(role, None)
        self.event("stop", role=role)

    def spawn(self, role):
        self.verify_binary()
        if self.owned(role):
            raise ValueError("session process already running")
        logger = None
        if role == "daemon":
            log = self.root / "evidence" / "daemon.log"
            fd = os.open(log, os.O_CREAT | os.O_TRUNC | os.O_WRONLY | os.O_NOFOLLOW, 0o600)
            with os.fdopen(fd, "w") as output:
                logger = subprocess.Popen([sys.executable, str(HERE), "--diagnostic-stream"],
                                          stdin=subprocess.PIPE, stdout=output,
                                          stderr=subprocess.DEVNULL, start_new_session=True)
        try:
            process = subprocess.Popen([self.data["binary"], "daemon" if role == "daemon" else "tui"],
                                       env=self.env(), start_new_session=role == "daemon",
                                       stdin=subprocess.DEVNULL if role == "daemon" else None,
                                       stdout=logger.stdin if logger else None,
                                       stderr=subprocess.STDOUT if logger else None)
        finally:
            if logger:
                logger.stdin.close()
        self.data["processes"][role] = {"pid": process.pid, "start": identity(process.pid)}
        self.event("start", role=role)
        return process

    def capture(self, timeout, evidence=None):
        self.verify_binary()
        if evidence is not None:
            self.record_provenance(evidence.parent)
        try:
            result = subprocess.run([self.data["binary"], "status"], env=self.env(),
                                    capture_output=True, text=True, timeout=timeout)
        except subprocess.TimeoutExpired as error:
            if evidence is not None and error.stdout:
                try:
                    acceptance_step.public_snapshot(error.stdout)
                except (ValueError, TypeError, KeyError):
                    pass
                else:
                    evidence.write_bytes(error.stdout)
            raise
        if result.returncode:
            raise StatusCaptureError("nonzero status")
        try:
            snapshot = acceptance_step.public_snapshot(result.stdout)
        except (ValueError, TypeError, KeyError):
            raise StatusCaptureError("schema rejection") from None
        if evidence is not None:
            evidence.write_text(result.stdout)
        return snapshot, result.stdout

    def ready(self, deadline):
        category = "transport unavailable"
        while time.monotonic() < deadline:
            if not self.owned("daemon"):
                category = "daemon exited"
                break
            try:
                self.capture(max(0.001, deadline - time.monotonic()))
                return
            except StatusCaptureError as error:
                category = str(error)
            except (OSError, subprocess.TimeoutExpired):
                # A tiny final polling budget must not erase a concrete rejection.
                pass
            time.sleep(min(0.02, max(0, deadline - time.monotonic())))
        if not self.owned("daemon"):
            category = "daemon exited"
        directory = self.root / "evidence"
        save(directory / "startup.json", {"at": now(), "category": category,
                                          "diagnostics": "daemon.log"})
        self.record_provenance(directory)
        raise StartupFailure(category, directory)

    def runner(self, args, callback=None):
        self.verify_binary()
        directory = self.evidence(args.name)
        options = ["--name", args.name, "--syncjetty", self.data["binary"],
                   "--checkpoint", str(args.checkpoint), "--timeout", str(args.timeout),
                   "--evidence-dir", str(directory)]
        if args.command == "restart":
            options += ["--stable", "--restart-check"]
        if callback is None:
            action = args.action[1:] if args.action[:1] == ["--"] else args.action
            if not action:
                raise ValueError("an explicit action is required")
            options += ["--", *action]
        old = os.environ.copy()
        try:
            os.environ.update(self.env())
            result = acceptance_step.main(options, action_callback=callback)
        finally:
            os.environ.clear()
            os.environ.update(old)
            if directory.is_dir():
                self.record_provenance(directory)
        self.event(args.command, name=args.name, evidence=str(directory), result=result)
        if result:
            raise ValueError("fail-fast runner rejected stage; evidence retained")


def initialize(root, binary, kind):
    # Never retain credentials/artifacts anywhere in the Git worktree.
    repo = HERE.parent.parent
    root = root.resolve()
    binary = binary.resolve(strict=True)
    if not binary.is_file() or not os.access(binary, os.X_OK):
        raise ValueError("select an existing executable")
    if root == repo or repo in root.parents:
        raise ValueError("session must be outside the checkout")
    # Linux Unix-domain socket paths include /syncjetty/control.sock.
    if len(os.fsencode(root / "runtime/syncjetty/control.sock")) >= 108:
        raise ValueError("choose a shorter private session path")
    root.mkdir(mode=0o700)
    for name in ("runtime", "state", "evidence", "bin"):
        (root / name).mkdir(mode=0o700)
    identifier = uuid.uuid4().hex
    save(root / "session.json", {"version": 1, "id": identifier, "root": str(root),
         "binary": str(binary), "created": now(), "keyring_application": "syncjetty-acceptance-" + identifier,
         "secret_tool": shutil.which("secret-tool"), "gates": {}, "processes": {},
         "blocked": None, "kind": kind, "events": []})
    write_keyring_shim(root)


def write_keyring_shim(root, session_root=None):
    # Keep production code/scope unchanged. Rewrite only the keyring application attribute.
    shim = root / "bin" / "secret-tool"
    shim.write_text(f"#!{sys.executable}\nimport os,sys\nfrom pathlib import Path\nsys.path.insert(0, {str(HERE.parent)!r})\nfrom live_acceptance import keyring\nkeyring(Path({str(session_root or root)!r}), sys.argv[1:])\n")
    shim.chmod(0o700)


def keyring(root, args):
    data = json.loads((root / "session.json").read_text())
    if not data["secret_tool"] or args.count("application") != 1:
        sys.exit(1)
    index = args.index("application") + 1
    if index >= len(args) or args[index] != "syncjetty" or args[0] not in ("lookup", "store"):
        sys.exit(1)
    args[index] = data["keyring_application"]
    os.execv(data["secret_tool"], [data["secret_tool"], *args])


def parser():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--session", type=Path, required=True, help="Private run directory outside Git; retain to resume")
    sub = p.add_subparsers(dest="command", required=True)
    init = sub.add_parser("init")
    init.add_argument("--binary", type=Path, required=True)
    init.add_argument("--kind", choices=KINDS, required=True, help="Evidence provenance; never inferred from account count")
    sub.add_parser("show")
    for name in ("start", "stop", "capture", "wait", "step", "restart", "tui"):
        command = sub.add_parser(name)
        command.add_argument("--timeout", type=seconds, default=15.0)
        if name in ("capture", "wait", "step", "restart", "tui"):
            command.add_argument("--name", type=label, required=True)
        if name in ("wait", "step", "restart", "tui"):
            command.add_argument("--checkpoint", type=Path, required=True)
        if name in ("step", "tui"):
            command.add_argument("--requires", choices=GATES, action="append", default=[])
        if name == "step":
            command.add_argument("action", nargs=argparse.REMAINDER)
    gate = sub.add_parser("gate")
    gate.add_argument("name", choices=GATES)
    gate.add_argument("decision", choices=("approved", "declined", "untested"))
    record = sub.add_parser("record")
    record.add_argument("--name", type=label, required=True)
    record.add_argument("--kind", choices=KINDS, required=True)
    record.add_argument("--outcome", choices=("passed", "failed", "untested"), required=True)
    handle = sub.add_parser("handle")
    handle.add_argument("--disposition", choices=("investigated", "harness-anomaly", "untested"), required=True)
    return p


def execute(session, args):
    command = args.command
    if command == "show":
        print(json.dumps(session.data, indent=2))
        return
    if command == "gate":
        session.data["gates"][args.name] = args.decision
        session.event("human-gate", name=args.name, decision=args.decision,
                      outcome="untested" if args.decision != "approved" else "permission-only")
        return
    if command == "record":
        session.event("observation", name=args.name, kind=args.kind, outcome=args.outcome)
        return
    if command == "handle":
        if not session.data["blocked"]:
            raise ValueError("no blocked failure to handle")
        session.event("failure-handled", failure=session.data["blocked"], disposition=args.disposition)
        session.data["blocked"] = None
        session.save()
        return
    deadline = time.monotonic() + args.timeout
    if command == "stop":
        session.stop("tui", deadline)
        session.stop("daemon", deadline)
        return
    if session.data["blocked"]:
        raise ValueError("session blocked: inspect retained evidence, then explicitly handle the failure")
    if command == "start":
        session.spawn("daemon")
        session.ready(deadline)
    elif command in ("capture", "wait"):
        directory = session.evidence(args.name)
        directory.mkdir(mode=0o700)
        expected = acceptance_step.public_snapshot(args.checkpoint.read_bytes()) if command == "wait" else None
        if expected is not None:
            acceptance_step.assert_settled(expected)
            save(directory / "expected.json", expected)
        attempt = 0
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError("specific settled checkpoint deadline exceeded")
            at = now()
            attempt += 1
            save(directory / f"{attempt}.json", {"at": at, "stage": args.name, "action": command})
            snapshot, raw = session.capture(remaining, directory / f"{attempt}.status.json")
            if expected is None:
                acceptance_step.assert_settled(snapshot)
                break
            try:
                acceptance_step.assert_settled(snapshot)
                if acceptance_step.stable_snapshot(snapshot) == acceptance_step.stable_snapshot(expected):
                    break
            except AssertionError:
                pass
            if time.monotonic() >= deadline:
                raise TimeoutError("specific settled checkpoint deadline exceeded")
            time.sleep(min(0.05, max(0, deadline - time.monotonic())))
        session.event(command, name=args.name, evidence=str(directory), kind=session.data["kind"])
        print(directory / f"{attempt}.status.json")
    elif command == "restart":
        if not session.owned("daemon"):
            raise ValueError("restart requires the recorded owned daemon")
        def restart(timeout):
            end = time.monotonic() + timeout
            session.stop("daemon", end)
            session.spawn("daemon")
            session.ready(end)
        session.runner(args, restart)
    elif command in ("step", "tui"):
        session.require(["original-account", "browser-consent", *args.requires])
        if command == "tui":
            if not sys.stdin.isatty() or not sys.stdout.isatty():
                raise ValueError("actual TUI requires an interactive terminal")
            if not session.owned("daemon"):
                raise ValueError("start the owned daemon before TUI navigation")
            def tui(timeout):
                terminal = sys.stdin.fileno()
                attributes = termios.tcgetattr(terminal)
                process = None
                try:
                    process = session.spawn("tui")
                    result = process.wait(timeout=timeout)
                    if result:
                        raise ValueError("TUI failed")
                    session.event("tui-closed", kind=session.data["kind"], outcome="not-yet-observed")
                finally:
                    try:
                        if process is not None and process.poll() is None:
                            session.stop("tui", time.monotonic() + 1)
                        else:
                            session.data["processes"].pop("tui", None)
                            session.save()
                    finally:
                        # SIGTERM/interrupt bypasses Rust Drop; restore the actual terminal.
                        termios.tcsetattr(terminal, termios.TCSANOW, attributes)
                        sys.stdout.write("\x1b[?1049l\x1b[?25h")
                        sys.stdout.flush()
            session.runner(args, tui)
        else:
            session.runner(args)


def main(argv=None):
    os.umask(0o077)
    args = parser().parse_args(argv)
    root = args.session.resolve()
    try:
        if args.command == "init":
            initialize(root, args.binary, args.kind)
            print("Private session created; no live authorization performed.")
            return 0
        private(root)
        fd = os.open(root / ".lock", os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
        with os.fdopen(fd, "w") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            session = Session(root)
            try:
                execute(session, args)
            except (Exception, KeyboardInterrupt):
                if args.command not in ("show", "gate", "record", "handle", "stop") and not session.data["blocked"]:
                    session.data["blocked"] = {"at": now(), "action": args.command,
                                               "name": getattr(args, "name", args.command)}
                    session.event("failure", failure=session.data["blocked"], error_kind=sys.exc_info()[0].__name__)
                raise
        return 0
    except (Exception, KeyboardInterrupt):
        error = sys.exc_info()[1]
        if isinstance(error, StartupFailure):
            print(f"Startup failed: {error.category}; private diagnostics: {error.directory}", file=sys.stderr)
        # Helper/JSON/OS errors may include URLs or secrets; never dump them by default.
        print("Acceptance command failed; inspect private session evidence. Resolve blocked failures with handle; stop remains available.", file=sys.stderr)
        return 1


if __name__ == "__main__":
    if sys.argv[1:] == ["--diagnostic-stream"]:
        diagnostic_stream()
    else:
        sys.exit(main())
